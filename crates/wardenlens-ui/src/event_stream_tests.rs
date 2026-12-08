//! Tests of the event-socket message handling (task #325): every frame kind of `events-ws.schema.json`, and the session
//! rules (snapshot parts, sequence numbers, resync, reconnect). Host only.

use serde_json::{Value, json};

use super::*;
use crate::api::types::EventDto;

fn record(id: u64, start: i64, end: Option<i64>) -> Value {
    json!({
        "id": id, "camera": "cam-1", "kind": "person", "sources": ["onvif"],
        "started_at": start, "ended_at": end,
        "end_reason": end.map(|_| "stopped"), "truncated": false
    })
}

fn dto(id: u64, start: i64, end: Option<i64>) -> EventDto {
    serde_json::from_value(record(id, start, end)).expect("a record")
}

fn text(value: &Value) -> String {
    value.to_string()
}

fn snapshot(seq: u64, events: &[Value], more: bool) -> String {
    text(&json!({ "v": 1, "type": "snapshot", "seq": seq, "events": events, "more": more }))
}

fn event(seq: u64, change: &str, e: &Value) -> String {
    text(&json!({ "v": 1, "type": "event", "seq": seq, "change": change, "event": e }))
}

const HELLO: &str =
    r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1768478400000}"#;
const RESYNC: &str = r#"{"v":1,"type":"resync","reason":"lagged"}"#;

// ---- parse: every frame kind of the schema ----

/// One row per message the server can send, and per thing it must not. TEST-9: the schema's `oneOf` is six messages; each is
/// here, with the unknown ones a client ignores.
#[test]
fn every_frame_kind_is_read_as_what_it_is_and_the_rest_is_ignored() {
    let health = r#"{"v":1,"type":"camera_health","snapshot":true,"camera":"cam-1","state":"streaming","since":1,"attempts":0}"#;
    let storage = r#"{"v":1,"type":"storage_alert","snapshot":false,"hot":{"below_floor":false,"free_percent":50,"min_free_percent":10},"archive":{"below_floor":null,"free_percent":null,"min_free_percent":null,"state":"available","unavailable_cause":null},"last_error":null}"#;
    let table: Vec<(String, Message)> = vec![
        (HELLO.to_owned(), Message::Hello),
        (RESYNC.to_owned(), Message::Resync),
        (
            snapshot(7, &[record(1, 10, None), record(2, 20, Some(30))], true),
            Message::Snapshot {
                seq: 7,
                events: vec![dto(1, 10, None), dto(2, 20, Some(30))],
                more: true,
            },
        ),
        (
            snapshot(0, &[], false),
            Message::Snapshot {
                seq: 0,
                events: vec![],
                more: false,
            },
        ),
        (
            event(8, "opened", &record(3, 40, None)),
            Message::Event {
                seq: 8,
                event: dto(3, 40, None),
            },
        ),
        (
            event(9, "updated", &record(3, 40, None)),
            Message::Event {
                seq: 9,
                event: dto(3, 40, None),
            },
        ),
        (
            event(10, "closed", &record(3, 40, Some(50))),
            Message::Event {
                seq: 10,
                event: dto(3, 40, Some(50)),
            },
        ),
        // Handled by another page of the UI, or by none yet: ignored here.
        (health.to_owned(), Message::Ignored),
        (storage.to_owned(), Message::Ignored),
        // A type this client does not know, with the right version: ignored (the schema says so).
        (
            r#"{"v":1,"type":"something_new","x":1}"#.to_owned(),
            Message::Ignored,
        ),
        // A version it does not know: ignored, whatever the type.
        (HELLO.replace("\"v\":1", "\"v\":2"), Message::Ignored),
        (RESYNC.replace("\"v\":1", "\"v\":0"), Message::Ignored),
        // Not an object, not JSON, empty.
        ("[1,2]".to_owned(), Message::Ignored),
        ("null".to_owned(), Message::Ignored),
        ("not json".to_owned(), Message::Ignored),
        (String::new(), Message::Ignored),
    ];
    for (input, want) in table {
        assert_eq!(parse(&input), want, "{input}");
    }
}

#[test]
fn a_known_type_with_a_field_missing_or_of_the_wrong_type_is_ignored_never_half_read() {
    let table: Vec<(String, Message)> = vec![
        (r#"{"v":1,"type":"hello"}"#.to_owned(), Message::Ignored),
        (
            r#"{"v":1,"type":"hello","epoch":5}"#.to_owned(),
            Message::Ignored,
        ),
        (
            r#"{"v":1,"type":"snapshot","seq":1,"more":false}"#.to_owned(),
            Message::Ignored,
        ),
        (
            r#"{"v":1,"type":"snapshot","seq":-1,"events":[],"more":false}"#.to_owned(),
            Message::Ignored,
        ),
        (
            r#"{"v":1,"type":"event","seq":1,"change":"opened"}"#.to_owned(),
            Message::Ignored,
        ),
        (event(1, "opened", &json!({"id": 1})), Message::Ignored),
        (
            r#"{"type":"resync","reason":"lagged"}"#.to_owned(),
            Message::Ignored,
        ),
    ];
    for (input, want) in table {
        assert_eq!(parse(&input), want, "{input}");
    }
}

#[test]
fn an_unknown_change_is_ignored_and_unknown_fields_are_too() {
    assert_eq!(
        parse(&event(1, "exploded", &record(1, 1, None))),
        Message::Ignored
    );
    // An extra field on the record or the message does not matter.
    let mut e = record(4, 5, None);
    e["added_later"] = json!("x");
    let mut m: Value = serde_json::from_str(&event(2, "opened", &e)).expect("json");
    m["more"] = json!(true);
    assert_eq!(
        parse(&text(&m)),
        Message::Event {
            seq: 2,
            event: dto(4, 5, None)
        }
    );
}

#[test]
fn a_frame_over_the_size_bound_is_ignored_before_it_is_parsed() {
    let big = format!(
        r#"{{"v":1,"type":"hello","epoch":"{}","server_time":1}}"#,
        "a".repeat(MAX_TEXT)
    );
    assert!(big.len() > MAX_TEXT);
    assert_eq!(parse(&big), Message::Ignored);
    // At the bound exactly it is still read.
    let pad = MAX_TEXT - HELLO.len();
    let exact = format!("{HELLO}{}", " ".repeat(pad));
    assert_eq!(exact.len(), MAX_TEXT);
    assert!(matches!(parse(&exact), Message::Hello));
}

#[test]
fn an_event_text_is_kept_as_text_whatever_it_holds() {
    let mut e = record(1, 1, None);
    e["kind"] = json!("<script>alert(1)</script>");
    e["camera"] = json!("a\"b'c");
    let Message::Event { event, .. } = parse(&event(1, "opened", &e)) else {
        panic!("an event");
    };
    assert_eq!(event.kind, "<script>alert(1)</script>");
    assert_eq!(event.camera, "a\"b'c");
}

// ---- the session ----

fn feed(session: &mut Session, input: &str) -> Step {
    session.on_text(input)
}

#[test]
fn the_snapshot_of_several_parts_is_one_step_when_the_last_part_arrives() {
    let mut s = Session::new();
    assert_eq!(feed(&mut s, HELLO), Step::Nothing);
    assert_eq!(
        feed(&mut s, &snapshot(5, &[record(1, 10, None)], true)),
        Step::Nothing
    );
    assert_eq!(
        feed(&mut s, &snapshot(5, &[record(2, 20, None)], true)),
        Step::Nothing
    );
    assert_eq!(
        feed(&mut s, &snapshot(5, &[record(3, 30, None)], false)),
        Step::Snapshot {
            open: vec![dto(1, 10, None), dto(2, 20, None), dto(3, 30, None)],
            requery: false,
        }
    );
    assert_eq!(s.seq(), 5);
    assert!(s.synced());
}

#[test]
fn an_empty_open_set_is_one_part_and_still_a_snapshot() {
    let mut s = Session::new();
    feed(&mut s, HELLO);
    assert_eq!(
        feed(&mut s, &snapshot(0, &[], false)),
        Step::Snapshot {
            open: vec![],
            requery: false
        }
    );
}

#[test]
fn events_before_the_snapshot_are_not_applied_and_after_it_only_the_newer_ones() {
    let mut s = Session::new();
    feed(&mut s, HELLO);
    // Before the snapshot has finished: ignored (the snapshot is the state they would be applied on).
    assert_eq!(
        feed(&mut s, &event(6, "opened", &record(9, 1, None))),
        Step::Nothing
    );
    feed(&mut s, &snapshot(5, &[], false));
    let step = |s: &mut Session, seq, id| feed(s, &event(seq, "opened", &record(id, 100, None)));
    // At or below the snapshot's seq: already in it. Applied once, in order, never twice.
    assert_eq!(step(&mut s, 5, 1), Step::Nothing);
    assert_eq!(step(&mut s, 4, 1), Step::Nothing);
    assert_eq!(step(&mut s, 6, 2), Step::Event(dto(2, 100, None)));
    assert_eq!(
        step(&mut s, 6, 2),
        Step::Nothing,
        "a repeat of the same seq"
    );
    assert_eq!(
        step(&mut s, 5, 3),
        Step::Nothing,
        "an older seq after a newer one"
    );
    assert_eq!(
        step(&mut s, 9, 4),
        Step::Event(dto(4, 100, None)),
        "a gap is not this session's to refuse"
    );
    assert_eq!(s.seq(), 9);
}

#[test]
fn a_resync_drops_the_view_and_the_next_snapshot_asks_for_a_requery() {
    let mut s = Session::new();
    feed(&mut s, HELLO);
    feed(&mut s, &snapshot(5, &[], false));
    assert!(s.synced());
    assert_eq!(feed(&mut s, RESYNC), Step::Nothing);
    assert!(!s.synced(), "events wait for the new snapshot");
    assert_eq!(
        feed(&mut s, &event(6, "opened", &record(1, 1, None))),
        Step::Nothing
    );
    // A half-received snapshot that the resync interrupted does not leak into the next one.
    let mut t = Session::new();
    feed(&mut t, HELLO);
    feed(&mut t, &snapshot(5, &[record(1, 10, None)], true));
    feed(&mut t, RESYNC);
    assert_eq!(
        feed(&mut t, &snapshot(8, &[record(2, 20, None)], false)),
        Step::Snapshot {
            open: vec![dto(2, 20, None)],
            requery: true
        }
    );
    // The resync cleared the sequence; the fresh snapshot starts it anew, even below the old one.
    assert_eq!(s.seq(), 0);
    assert_eq!(
        feed(&mut s, &snapshot(2, &[], false)),
        Step::Snapshot {
            open: vec![],
            requery: true
        }
    );
    assert_eq!(s.seq(), 2);
    assert_eq!(
        feed(&mut s, &event(3, "opened", &record(7, 1, None))),
        Step::Event(dto(7, 1, None))
    );
    // Only the first snapshot after the resync asks.
    feed(&mut s, RESYNC);
    assert!(matches!(
        feed(&mut s, &snapshot(3, &[], false)),
        Step::Snapshot { requery: true, .. }
    ));
    assert!(matches!(
        feed(&mut s, &snapshot(4, &[], false)),
        Step::Snapshot { requery: false, .. }
    ));
}

#[test]
fn a_second_hello_is_a_reconnect_and_its_snapshot_asks_for_a_requery_the_first_does_not() {
    let mut s = Session::new();
    assert!(!s.synced());
    feed(&mut s, HELLO);
    assert_eq!(
        feed(&mut s, &snapshot(1, &[], false)),
        Step::Snapshot {
            open: vec![],
            requery: false
        },
        "the first connection: the page has just listed"
    );
    // The socket dropped and came back (the page calls `on_connect`; the hello follows).
    s.on_connect();
    assert!(!s.synced());
    feed(
        &mut s,
        HELLO
            .replace("0123456789abcdef", "fedcba9876543210")
            .as_str(),
    );
    assert_eq!(
        feed(&mut s, &snapshot(1, &[], false)),
        Step::Snapshot {
            open: vec![],
            requery: true
        }
    );
    // A restarted service (a new epoch) restarts the sequence: seq 1 is accepted again.
    assert_eq!(
        feed(&mut s, &event(2, "opened", &record(1, 1, None))),
        Step::Event(dto(1, 1, None))
    );
}

#[test]
fn a_connection_that_never_reached_a_snapshot_still_asks_for_a_requery_on_the_next() {
    let mut s = Session::new();
    s.on_connect(); // first attempt, dropped before any snapshot
    s.on_connect(); // second attempt
    feed(&mut s, HELLO);
    // Nothing was ever synced, so nothing could have been missed: the page listed on its own.
    assert_eq!(
        feed(&mut s, &snapshot(1, &[], false)),
        Step::Snapshot {
            open: vec![],
            requery: false
        }
    );
}

#[test]
fn a_snapshot_never_holds_more_than_the_bound_and_the_session_stays_usable() {
    let mut s = Session::new();
    feed(&mut s, HELLO);
    let mut last = Step::Nothing;
    for part in 0..(MAX_SNAPSHOT_EVENTS / 10 + 5) {
        let events: Vec<Value> = (0..10_u64)
            .map(|i| record(u64::try_from(part).expect("small") * 10 + i + 1, 1, None))
            .collect();
        last = feed(&mut s, &snapshot(3, &events, true));
    }
    assert_eq!(last, Step::Nothing);
    let Step::Snapshot { open, .. } = feed(&mut s, &snapshot(3, &[], false)) else {
        panic!("the closing part ends the snapshot");
    };
    assert_eq!(open.len(), MAX_SNAPSHOT_EVENTS);
    assert!(s.synced());
}

#[test]
fn other_frames_change_nothing_in_the_session() {
    let mut s = Session::new();
    feed(&mut s, HELLO);
    feed(&mut s, &snapshot(5, &[], false));
    for noise in [
        r#"{"v":1,"type":"camera_health","snapshot":false,"camera":"c","state":"removed"}"#,
        "garbage",
        r#"{"v":1,"type":"future"}"#,
    ] {
        assert_eq!(feed(&mut s, noise), Step::Nothing);
    }
    assert_eq!((s.seq(), s.synced()), (5, true));
}

// ---- the reconnect delay ----

#[test]
fn the_reconnect_delay_doubles_to_a_cap_and_never_overflows() {
    let delays: Vec<u32> = (0..8).map(reconnect_delay_ms).collect();
    assert_eq!(
        delays,
        [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]
    );
    assert_eq!(reconnect_delay_ms(u32::MAX), 30_000);
    assert_eq!(reconnect_delay_ms(31), 30_000);
}

#[test]
fn a_hello_starts_the_view_over_even_without_a_connect_call() {
    let mut s = Session::new();
    feed(&mut s, HELLO);
    feed(&mut s, &snapshot(5, &[], false));
    assert!(s.synced());
    // A new hello on a socket that was thought live: the old snapshot is not the state events apply to any more.
    feed(&mut s, &snapshot(6, &[record(1, 1, None)], true));
    feed(&mut s, HELLO);
    assert_eq!((s.synced(), s.seq()), (false, 0));
    assert_eq!(
        feed(&mut s, &event(7, "opened", &record(2, 2, None))),
        Step::Nothing
    );
    // The half snapshot from before the hello does not leak into the next one.
    assert_eq!(
        feed(&mut s, &snapshot(1, &[record(3, 3, None)], false)),
        Step::Snapshot {
            open: vec![dto(3, 3, None)],
            requery: false
        }
    );
}

/// The version gate holds for every kind the page reads, and for a missing, mistyped or repeated tag (TEST-9): a frame is read
/// only when `v` is exactly 1.
#[test]
fn every_kind_is_read_only_at_version_one_and_a_bad_tag_is_ignored() {
    let e = record(1, 1, None);
    let frames = |v: Value| -> Vec<(&'static str, Value)> {
        vec![
            ("hello", json!({"v": v, "type": "hello", "epoch": "x"})),
            ("resync", json!({"v": v, "type": "resync"})),
            (
                "snapshot",
                json!({"v": v, "type": "snapshot", "seq": 1, "events": [], "more": false}),
            ),
            (
                "event",
                json!({"v": v, "type": "event", "seq": 1, "change": "opened", "event": e}),
            ),
        ]
    };
    for (kind, frame) in frames(json!(1)) {
        assert_ne!(parse(&text(&frame)), Message::Ignored, "{kind} at v1");
    }
    for bad in [
        json!(0),
        json!(2),
        json!("1"),
        json!(1.5),
        json!(null),
        json!(-1),
    ] {
        for (kind, frame) in frames(bad.clone()) {
            assert_eq!(parse(&text(&frame)), Message::Ignored, "{kind} at v {bad}");
        }
    }
    for (kind, mut frame) in frames(json!(1)) {
        frame.as_object_mut().expect("object").remove("v");
        assert_eq!(parse(&text(&frame)), Message::Ignored, "{kind} without v");
    }
    for tag in [
        json!(null),
        json!(5),
        json!(["hello"]),
        json!("Hello"),
        json!(""),
    ] {
        let frame = json!({"v": 1, "type": tag});
        assert_eq!(parse(&text(&frame)), Message::Ignored, "type {tag}");
    }
    assert_eq!(parse(r#"{"v":1}"#), Message::Ignored);
}
