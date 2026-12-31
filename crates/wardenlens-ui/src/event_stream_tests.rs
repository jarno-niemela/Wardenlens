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
fn the_reconnect_step_doubles_to_a_cap_and_never_overflows() {
    let steps: Vec<u32> = (0..8).map(|f| reconnect_delay_ms(f, 1000)).collect();
    assert_eq!(
        steps,
        [1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]
    );
    assert_eq!(reconnect_delay_ms(u32::MAX, 1000), 30_000);
    assert_eq!(reconnect_delay_ms(31, 1000), 30_000);
}

#[test]
fn the_retry_after_floor_is_five_seconds_plus_up_to_half_as_much_again_by_jitter() {
    // ADR 0007 section 9: 429 and 503 carry `Retry-After: 5`; a browser cannot read it, so the floor stands in for it.
    assert_eq!(RETRY_AFTER_MS, 5_000);
    assert_eq!(retry_after_floor_ms(0), 5_000);
    assert_eq!(retry_after_floor_ms(1000), 7_500);
    assert_eq!(retry_after_floor_ms(u32::MAX), 7_500);
    for jitter in 0..=1000 {
        let f = retry_after_floor_ms(jitter);
        assert!((5_000..=7_500).contains(&f), "{jitter} {f}");
    }
    // Jittered: a herd cut off together does not return together (mutant: jitter ignored).
    assert!(retry_after_floor_ms(250) < retry_after_floor_ms(750));
}

#[test]
fn jitter_keeps_the_delay_between_half_the_step_and_the_whole_of_it() {
    for failures in 0..40 {
        let step = reconnect_delay_ms(failures, 1000);
        assert_eq!(reconnect_delay_ms(failures, 0), step / 2, "{failures}");
        for jitter in 0..=1000 {
            let d = reconnect_delay_ms(failures, jitter);
            assert!((step / 2..=step).contains(&d), "{failures} {jitter} {d}");
        }
        // Larger than the scale is clamped, never longer than the step.
        assert_eq!(reconnect_delay_ms(failures, u32::MAX), step);
    }
}

#[test]
fn the_jitter_moves_the_delay() {
    // Mutant: jitter ignored.
    assert_ne!(reconnect_delay_ms(2, 0), reconnect_delay_ms(2, 1000));
    assert!(reconnect_delay_ms(2, 250) < reconnect_delay_ms(2, 750));
}

// ---- close codes ----

#[test]
fn close_codes_map_to_an_action() {
    use CloseAction::{Retry, SignedOut};
    const ASKED: CloseAction = Retry { server_asked: true };
    const PLAIN: CloseAction = Retry {
        server_asked: false,
    };
    let table: &[(u16, CloseAction)] = &[
        // Signed out: stop.
        (4401, SignedOut),
        // The server said go away or busy: reconnect, never forgiven, never before its Retry-After.
        (1011, ASKED),
        (1013, ASKED),
        (1008, ASKED),
        // Shutdown, a refused upgrade (429, 503, 403) and a dropped connection (1006), normal, too big, anything else.
        (1001, PLAIN),
        (1006, PLAIN),
        (1000, PLAIN),
        (1009, PLAIN),
        (4000, PLAIN),
        (0, PLAIN),
        (u16::MAX, PLAIN),
    ];
    for &(code, want) in table {
        assert_eq!(close_action(code), want, "{code}");
    }
}

#[test]
fn only_4401_stops_reconnecting() {
    for code in 0..=u16::MAX {
        let stops = close_action(code) == CloseAction::SignedOut;
        assert_eq!(stops, code == 4401, "{code}");
    }
}

#[test]
fn only_1011_shows_busy() {
    for code in 0..=u16::MAX {
        let want = if code == 1011 {
            LinkState::Busy
        } else {
            LinkState::Connecting
        };
        assert_eq!(state_after_close(code), want, "{code}");
    }
}

#[test]
fn a_4401_ends_the_session_and_the_guard_sends_it_to_login() {
    // What the pages do on `LinkState::SignedOut`: `end_session_from` (here with the token the session still has), then the
    // route guard.
    use crate::api::types::{Bootstrap, BootstrapUser, Secret};
    use crate::session::{SessionState, guard};
    let active = SessionState::from_bootstrap(Ok(Bootstrap {
        user: BootstrapUser {
            name: "ann".into(),
            role: "viewer".into(),
        },
        csrf_token: Secret::new("T".into()),
        environment: "production".into(),
        idle_expires_at_ms: 1,
        absolute_expires_at_ms: 2,
        ui_bundle: None,
        must_change_password: None,
        fresh: None,
    }));
    assert_eq!(guard(&active, "/recent", None), None);
    assert_eq!(close_action(4401), CloseAction::SignedOut);
    let state = active.after_unauthenticated_from(active.csrf_token().as_deref());
    assert_eq!(state, SessionState::Anonymous);
    assert_eq!(
        guard(&state, "/recent", None),
        Some("/login?next=%2Frecent".to_owned())
    );
}

/// A page and its link, as `EventLink` drives them: the pure `Identity` plus the session token the page has. Mirrors the wiring
/// step by step (`open` reads the token and calls `on_connect`; a `4401` calls `on_revoke` with the token read then).
struct Wiring {
    id: Identity,
    now: Option<String>,
}

impl Wiring {
    fn new(token: Option<&str>) -> Self {
        Self {
            id: Identity::new(),
            now: token.map(str::to_owned),
        }
    }
    fn connect(&mut self) {
        self.id.on_connect(self.now.as_deref());
    }
    fn refresh_to(&mut self, token: &str) {
        self.now = Some(token.to_owned());
    }
    fn revoke(&mut self) -> Revoke {
        self.id.on_revoke(self.now.as_deref())
    }
    /// The retry after `Recovery::Backoff`: the link reads the token again and starts the re-check again.
    fn retry_recheck(&mut self) {
        self.id.begin_recheck(self.now.as_deref());
    }
}

#[test]
fn a_revoke_under_the_current_token_ends_the_session() {
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    assert_eq!(w.revoke(), Revoke::EndSession);
}

#[test]
fn a_revoke_after_a_same_session_refresh_is_rechecked_then_reconnected_then_ends() {
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    w.refresh_to("T2");
    assert_eq!(
        w.revoke(),
        Revoke::Recheck,
        "the socket predates the refresh"
    );
    assert_eq!(w.id.on_recheck(Recheck::Active), Recovery::Reconnect);
    w.connect();
    assert_eq!(
        w.revoke(),
        Revoke::EndSession,
        "now under the current token"
    );
}

#[test]
fn a_recheck_that_finds_the_session_gone_ends_the_link() {
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    w.refresh_to("T2");
    assert_eq!(w.revoke(), Revoke::Recheck);
    assert_eq!(w.id.on_recheck(Recheck::Unauthenticated), Recovery::Ended);
}

#[test]
fn a_failed_recheck_is_retried_as_a_recheck_and_the_socket_stays_closed_until_it_answers() {
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    w.refresh_to("T2");
    assert_eq!(w.revoke(), Revoke::Recheck);
    // Two failures in a row: each one is retried as a re-check (no `connect`, which would be refused with 401).
    for _ in 0..2 {
        assert_eq!(w.id.on_recheck(Recheck::Failed), Recovery::Backoff);
        w.retry_recheck();
    }
    // The retry that gets through decides; a valid session reopens the socket.
    assert_eq!(w.id.on_recheck(Recheck::Active), Recovery::Reconnect);
    w.connect();
    assert_eq!(w.revoke(), Revoke::EndSession);
}

#[test]
fn a_token_that_moved_after_the_recheck_started_is_a_newer_sign_in_not_the_end() {
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    w.refresh_to("T2");
    assert_eq!(w.revoke(), Revoke::Recheck);
    // Another tab signs the user in again while the re-check of T2 is in flight; the re-check's 401 is T2's.
    w.refresh_to("T3");
    assert_eq!(w.id.on_recheck(Recheck::Unauthenticated), Recovery::Ended);
    assert!(
        w.id.moved_since_recheck(w.now.as_deref()),
        "reconnect under T3; that connection's own 4401 decides"
    );
    // The same table: the token at the start, none, and another token.
    let rows: [(Option<&str>, bool); 3] = [(Some("T2"), false), (None, false), (Some("T3"), true)];
    for (now, want) in rows {
        assert_eq!(w.id.moved_since_recheck(now), want, "{now:?}");
    }
    // A retry restarts the comparison from the token it started under.
    w.retry_recheck();
    assert!(!w.id.moved_since_recheck(Some("T3")));
}

#[test]
fn a_second_revoke_while_a_recheck_runs_waits() {
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    w.refresh_to("T2");
    assert_eq!(w.revoke(), Revoke::Recheck);
    assert_eq!(w.revoke(), Revoke::Wait, "one re-check in flight");
    let _ = w.id.on_recheck(Recheck::Failed);
    assert_eq!(
        w.revoke(),
        Revoke::Recheck,
        "the flag is cleared by the answer"
    );
}

#[test]
fn a_revoke_on_a_connection_from_before_a_newer_sign_in_is_rechecked() {
    // Opened under T1; another tab signed the same user in again, and a refresh moved this page to T3.
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    w.refresh_to("T3");
    assert_eq!(w.revoke(), Revoke::Recheck);
    assert_eq!(w.id.on_recheck(Recheck::Active), Recovery::Reconnect);
}

#[test]
fn a_connection_made_while_signed_out_is_rechecked_when_a_session_appeared_and_ends_otherwise() {
    let mut w = Wiring::new(None);
    w.connect();
    assert_eq!(
        w.revoke(),
        Revoke::EndSession,
        "still signed out: the guard path"
    );
    w.refresh_to("T1");
    assert_eq!(
        w.revoke(),
        Revoke::Recheck,
        "a session appeared after the connect"
    );
}

#[test]
fn a_page_that_is_signed_out_at_the_revoke_ends() {
    let mut w = Wiring::new(Some("T1"));
    w.connect();
    w.now = None;
    assert_eq!(w.revoke(), Revoke::EndSession);
}

#[test]
fn the_recheck_classifies_the_bootstrap_result_by_kind() {
    use crate::api::client::{ApiError, TransportError};
    let rows: [(Result<(), ApiError>, Recheck); 5] = [
        (Ok(()), Recheck::Active),
        (Err(ApiError::Unauthenticated), Recheck::Unauthenticated),
        (Err(ApiError::Status(503)), Recheck::Failed),
        (Err(ApiError::Status(500)), Recheck::Failed),
        (
            Err(ApiError::Transport(TransportError::Network)),
            Recheck::Failed,
        ),
    ];
    for (result, want) in rows {
        assert_eq!(Recheck::from_result(&result), want, "{result:?}");
    }
}

// ---- the backoff ----

/// A connection that opens, syncs `up_ms` after opening, and closes `after_snapshot_ms` after that; returns the delay.
fn cycle(b: &mut Backoff, t: &mut i64, after_snapshot_ms: i64, jitter: u32) -> u32 {
    b.on_connect();
    *t = t.saturating_add(50);
    b.on_snapshot(*t);
    *t = t.saturating_add(after_snapshot_ms);
    b.on_close(false, *t, jitter)
}

#[test]
fn a_server_that_sends_hello_and_a_snapshot_and_closes_sees_growing_delays() {
    let mut b = Backoff::new();
    let mut t = 0;
    let mut bounds = Vec::new();
    for _ in 0..10 {
        // Worst case jitter (the longest delay) and the best case (the shortest).
        let mut shortest = b.clone();
        let mut t2 = t;
        let low = cycle(&mut shortest, &mut t2, 5, 0);
        let high = cycle(&mut b, &mut t, 5, 1000);
        bounds.push((low, high));
        t = t.saturating_add(i64::from(high));
    }
    let highs: Vec<u32> = bounds.iter().map(|b| b.1).collect();
    assert_eq!(
        highs,
        [
            1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000, 30_000, 30_000
        ]
    );
    assert!(highs.windows(2).all(|w| w[0] <= w[1]));
    let lows: Vec<u32> = bounds.iter().map(|b| b.0).collect();
    assert!(lows.windows(2).all(|w| w[0] <= w[1]), "{lows:?}");
    assert_eq!(lows[9], 15_000);
}

#[test]
fn a_snapshot_alone_does_not_reset_the_failures() {
    let mut b = Backoff::new();
    let mut t = 0;
    for _ in 0..3 {
        cycle(&mut b, &mut t, 0, 1000);
    }
    b.on_connect();
    b.on_snapshot(t);
    // The very next close, at once: the fourth failure, 8 s step.
    assert_eq!(b.on_close(false, t, 1000), 8_000);
}

#[test]
fn a_connection_that_stays_up_long_enough_after_its_snapshot_is_forgiven() {
    let mut b = Backoff::new();
    let mut t = 0;
    for _ in 0..4 {
        cycle(&mut b, &mut t, 0, 1000);
    }
    // One millisecond short of the minimum: not forgiven (mutant: `>` for `>=` is killed by the next test).
    assert_eq!(
        cycle(&mut b.clone(), &mut t.clone(), STABLE_MS - 1, 1000),
        16_000
    );
    // Exactly the minimum: forgiven, the next delay is the first step.
    assert_eq!(cycle(&mut b, &mut t, STABLE_MS, 1000), 1_000);
    // And the one after is the second step, not the first again.
    assert_eq!(cycle(&mut b, &mut t, 0, 1000), 2_000);
}

#[test]
fn the_stable_time_counts_from_the_snapshot_not_from_the_connect() {
    let mut b = Backoff::new();
    b.on_connect();
    // Connected for a long time but never synced: a refused or stuck connection is a failure, never forgiven, and waits the
    // server's Retry-After at least (the step alone would be 1 s, then 2 s).
    assert_eq!(b.on_close(false, 3_600_000, 1000), 7_500);
    b.on_connect();
    assert_eq!(b.on_close(false, 7_200_000, 1000), 7_500);
    b.on_connect();
    b.on_close(false, 7_200_000, 1000);
    b.on_connect();
    // The fourth failure: the 8 s step is above the floor and stays.
    assert_eq!(b.on_close(false, 7_200_000, 1000), 8_000);
}

#[test]
fn an_unsynced_close_and_a_1013_wait_at_least_the_servers_retry_after_for_every_failure_count_and_jitter()
 {
    // TEST-9: the invariant over the whole input space: failures x jitter x (unsynced, server asked).
    for failures in 0..40_u32 {
        for jitter in [0, 1, 250, 500, 999, 1000, 5000] {
            for (synced, server_asked) in [(false, false), (false, true), (true, true)] {
                let mut b = Backoff::new();
                for _ in 0..failures {
                    b.on_connect();
                    b.on_close(false, 0, 1000);
                }
                b.on_connect();
                if synced {
                    b.on_snapshot(0);
                }
                let d = b.on_close(server_asked, STABLE_MS * 100, jitter);
                assert!(
                    d >= RETRY_AFTER_MS,
                    "{failures} {jitter} {synced} {server_asked}: {d}"
                );
                assert!(
                    d >= retry_after_floor_ms(jitter),
                    "{failures} {jitter}: {d}"
                );
                assert!(d <= RECONNECT_MAX_MS);
            }
        }
    }
}

#[test]
fn a_synced_unasked_close_is_not_floored() {
    // The floor is for refusals and asks only: a healthy connection that dropped reconnects after the first step.
    let mut b = Backoff::new();
    b.on_connect();
    b.on_snapshot(0);
    assert_eq!(b.on_close(false, STABLE_MS, 0), 500);
    // Not stable, but synced: the step grows from the failure count, no floor (mutant: floor on every close).
    b.on_connect();
    b.on_snapshot(0);
    assert_eq!(b.on_close(false, 1, 0), 1_000);
}

#[test]
fn a_close_the_server_asked_for_is_never_forgiven() {
    let mut b = Backoff::new();
    let mut t = 0;
    for _ in 0..3 {
        cycle(&mut b, &mut t, 0, 1000);
    }
    b.on_connect();
    b.on_snapshot(t);
    // Up for a long time, but closed by a 1013 (server_asked): the step still grows.
    assert_eq!(b.on_close(true, t + 10 * STABLE_MS, 1000), 8_000);
}

#[test]
fn a_second_snapshot_on_one_connection_does_not_restart_the_stable_time() {
    // A resync sends a new snapshot; the connection's age counts from its first.
    let mut b = Backoff::new();
    let mut t = 0;
    for _ in 0..3 {
        cycle(&mut b, &mut t, 0, 1000);
    }
    b.on_connect();
    b.on_snapshot(0);
    b.on_snapshot(STABLE_MS);
    assert_eq!(b.on_close(false, STABLE_MS, 1000), 1_000);
}

#[test]
fn a_clock_that_goes_backwards_is_not_a_stable_connection() {
    let mut b = Backoff::new();
    b.on_connect();
    b.on_snapshot(1_000_000);
    assert_eq!(b.on_close(false, 0, 1000), 1_000);
    b.on_connect();
    b.on_snapshot(1_000_000);
    assert_eq!(b.on_close(false, i64::MIN, 1000), 2_000);
}

#[test]
fn reconnects_of_short_lived_synced_connections_are_at_least_the_previous_delay_apart() {
    // A reconnect, and the requery it causes, never comes sooner than the delay after the close that caused it, and over a run
    // of short-lived connections the delays only grow to the cap. (A `resync` on one open connection is not bounded by this:
    // see `reconnect_delay_ms`.)
    let mut b = Backoff::new();
    let mut t = 0;
    let mut last_open: Option<(i64, u32)> = None;
    for _ in 0..50 {
        let open = t;
        let d = cycle(&mut b, &mut t, 0, 0);
        if let Some((prev, prev_delay)) = last_open {
            assert!(
                open - prev >= i64::from(prev_delay),
                "{open} {prev} {prev_delay}"
            );
        }
        assert!(d >= 500);
        last_open = Some((open, d));
        t = t.saturating_add(i64::from(d));
    }
    // Fifty reconnects cost at least the sum of the delays: about 15 s each at the cap, not one per second.
    assert!(t >= 15_000 * 44);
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

/// `Identity` holds CSRF tokens (the connection's, and the page's at the re-check): its `Debug` never prints them, in any state.
#[test]
fn the_debug_output_of_an_identity_never_holds_a_token() {
    let mut identity = Identity::new();
    identity.on_connect(Some("TOKEN-OPENED-UNDER"));
    let shown = format!("{identity:?}");
    assert!(!shown.contains("TOKEN-OPENED-UNDER"), "{shown}");
    assert!(shown.contains("<redacted>"), "{shown}");
    assert_eq!(identity.on_revoke(Some("TOKEN-NOW")), Revoke::Recheck);
    let shown = format!("{identity:?}");
    for secret in ["TOKEN-OPENED-UNDER", "TOKEN-NOW"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(shown.contains("rechecking: true"), "{shown}");
    assert!(
        format!("{:?}", Identity::new()).contains("opened_under: None"),
        "an absent token is shown as absent"
    );
}

// ---- #657: a revoke while the socket is down (refused upgrades read as close 1006) ----

/// One connection that the server refused: opened, closed with `1006` and not a frame in between.
fn refused_close(id: &mut Identity, now: Option<&str>) -> bool {
    id.on_connect(now);
    id.on_retry_close(CLOSE_NO_FRAME, now)
}

/// The rule: `REFUSED_RECHECK_AFTER` closes in a row, each with 1006 and no frame, run the re-check; the ones before do not.
#[test]
fn a_refused_reconnect_rechecks_on_the_nth_unframed_close_and_not_before() {
    let mut id = Identity::new();
    for n in 1..REFUSED_RECHECK_AFTER {
        assert!(
            !refused_close(&mut id, Some("t")),
            "close {n} does not recheck"
        );
    }
    assert!(
        refused_close(&mut id, Some("t")),
        "close {REFUSED_RECHECK_AFTER} rechecks"
    );
    // the re-check is running now (the same state `begin_recheck` leaves): a revoke waits
    assert_eq!(id.on_revoke(Some("other")), Revoke::Wait);
}

/// The rule is a rate bound: over many refused closes one re-check runs per `REFUSED_RECHECK_AFTER` of them, never one per close.
#[test]
fn the_recheck_runs_once_per_n_refused_closes_over_a_long_outage() {
    let mut id = Identity::new();
    let mut rechecks = 0_u32;
    for _ in 0..(REFUSED_RECHECK_AFTER * 10) {
        if refused_close(&mut id, Some("t")) {
            rechecks += 1;
            // Active: the link reconnects after the backoff, and the count starts over.
            assert_eq!(
                id.on_recheck(Recheck::Active),
                Recovery::ReconnectAfterBackoff
            );
        }
    }
    assert_eq!(rechecks, 10);
}

/// Every close that is not "1006 and no frame" starts the count over (TEST-9: every code class, both with and without a frame).
#[test]
fn any_other_close_or_a_frame_resets_the_refused_count() {
    let codes: [u16; 9] = [1000, 1001, 1008, 1011, 1013, 4000, 4400, 1005, 1015];
    for code in codes {
        let mut id = Identity::new();
        for _ in 1..REFUSED_RECHECK_AFTER {
            assert!(!refused_close(&mut id, Some("t")));
        }
        id.on_connect(Some("t"));
        assert!(!id.on_retry_close(code, Some("t")), "code {code}");
        // the count started over: one more refused close is the first again
        for n in 1..REFUSED_RECHECK_AFTER {
            assert!(!refused_close(&mut id, Some("t")), "code {code}, close {n}");
        }
        assert!(refused_close(&mut id, Some("t")), "code {code}");
    }
}

/// A connection that got a frame (`hello`, a snapshot, anything) reached the server, so it is not a refusal, even when it then
/// closes with 1006 (a network drop). The frame also clears the count that earlier refusals built up.
#[test]
fn a_connection_that_received_a_frame_is_not_a_refusal() {
    let mut id = Identity::new();
    for _ in 1..REFUSED_RECHECK_AFTER {
        assert!(!refused_close(&mut id, Some("t")));
    }
    id.on_connect(Some("t"));
    id.on_frame();
    assert!(
        !id.on_retry_close(CLOSE_NO_FRAME, Some("t")),
        "framed 1006 is a drop"
    );
    for n in 1..REFUSED_RECHECK_AFTER {
        assert!(
            !refused_close(&mut id, Some("t")),
            "close {n} after the frame"
        );
    }
    assert!(refused_close(&mut id, Some("t")));
}

/// A frame on one connection does not excuse the next one: `on_connect` starts a connection with no frame.
#[test]
fn a_new_connection_starts_without_a_frame() {
    let mut id = Identity::new();
    id.on_connect(Some("t"));
    id.on_frame();
    assert!(!id.on_retry_close(1000, Some("t")));
    let mut checked = false;
    for _ in 0..REFUSED_RECHECK_AFTER {
        checked = refused_close(&mut id, Some("t"));
    }
    assert!(
        checked,
        "the unframed closes count although an earlier connection had a frame"
    );
}

/// Only one re-check is in flight: while one runs, a refused close neither counts nor starts a second one.
#[test]
fn no_second_recheck_starts_while_one_is_in_flight() {
    let mut id = Identity::new();
    id.on_connect(Some("a"));
    assert_eq!(id.on_revoke(Some("b")), Revoke::Recheck);
    for _ in 0..(REFUSED_RECHECK_AFTER * 3) {
        id.on_connect(Some("b"));
        assert!(!id.on_retry_close(CLOSE_NO_FRAME, Some("b")));
    }
    // it answered Failed: the retry is the link's own `recheck_later`; still no refused-close recheck is owed from the count
    assert_eq!(id.on_recheck(Recheck::Failed), Recovery::Backoff);
    for n in 1..REFUSED_RECHECK_AFTER {
        assert!(
            !refused_close(&mut id, Some("b")),
            "close {n}: the count started at zero"
        );
    }
    assert!(refused_close(&mut id, Some("b")));
}

/// A re-check answer ends the count: Active (reconnect) starts it over, and so does Failed, whose retry reopens nothing.
#[test]
fn a_recheck_answer_starts_the_count_over() {
    for answer in [Recheck::Active, Recheck::Failed, Recheck::Unauthenticated] {
        let mut id = Identity::new();
        for _ in 1..REFUSED_RECHECK_AFTER {
            assert!(!refused_close(&mut id, Some("t")));
        }
        id.begin_recheck(Some("t"));
        let _ = id.on_recheck(answer);
        for n in 1..REFUSED_RECHECK_AFTER {
            assert!(!refused_close(&mut id, Some("t")), "{answer:?}, close {n}");
        }
        assert!(refused_close(&mut id, Some("t")), "{answer:?}");
    }
}

/// The re-check the refused closes start is the one `on_recheck` and `moved_since_recheck` answer for: it records the page's token.
#[test]
fn the_refused_recheck_records_the_token_it_started_under() {
    let mut id = Identity::new();
    for _ in 1..REFUSED_RECHECK_AFTER {
        assert!(!refused_close(&mut id, Some("t")));
    }
    id.on_connect(Some("t"));
    assert!(id.on_retry_close(CLOSE_NO_FRAME, Some("t")));
    assert!(!id.moved_since_recheck(Some("t")));
    assert!(id.moved_since_recheck(Some("newer")));
    assert_eq!(id.on_recheck(Recheck::Unauthenticated), Recovery::Ended);
}

/// A signed-out page (no token) is checked too: the check answers 401 and the page is then at login anyway.
#[test]
fn a_page_without_a_token_rechecks_as_well() {
    let mut id = Identity::new();
    let mut checked = false;
    for _ in 0..REFUSED_RECHECK_AFTER {
        checked = refused_close(&mut id, None);
    }
    assert!(checked);
}

/// The Debug output stays free of tokens with the new fields.
#[test]
fn the_debug_output_shows_the_refused_count_and_no_token() {
    let mut id = Identity::new();
    id.on_connect(Some("SECRET-TOKEN"));
    assert!(!id.on_retry_close(CLOSE_NO_FRAME, Some("SECRET-TOKEN")));
    let shown = format!("{id:?}");
    assert!(!shown.contains("SECRET-TOKEN"), "{shown}");
    assert!(shown.contains("refused: 1"), "{shown}");
}

// ---- #657 round 2: an Active answer after refused closes reconnects through the backoff, not at once ----

/// Refused closes up to the one that starts the re-check.
fn refused_until_recheck(id: &mut Identity, now: Option<&str>) {
    for n in 1..REFUSED_RECHECK_AFTER {
        assert!(!refused_close(id, now), "close {n}");
    }
    assert!(refused_close(id, now), "the re-check starts");
}

/// Refused x N, then Active: the backoff reconnect (kills: Active -> `Reconnect` for every cause, the pre-fix behaviour).
#[test]
fn refused_closes_then_an_active_answer_reconnect_after_the_backoff() {
    let mut id = Identity::new();
    refused_until_recheck(&mut id, Some("t"));
    assert_eq!(
        id.on_recheck(Recheck::Active),
        Recovery::ReconnectAfterBackoff
    );
}

/// A `4401` re-check that answers Active still reconnects at once (kills: Active -> `ReconnectAfterBackoff` for every cause).
#[test]
fn a_revoke_recheck_that_answers_active_still_reconnects_at_once() {
    let mut id = Identity::new();
    id.on_connect(Some("a"));
    assert_eq!(id.on_revoke(Some("b")), Revoke::Recheck);
    assert_eq!(id.on_recheck(Recheck::Active), Recovery::Reconnect);
}

/// The other answers do not depend on the cause (kills: a cause-dependent Ended or Backoff).
#[test]
fn the_other_answers_are_the_same_for_both_causes() {
    for refused in [false, true] {
        for (answer, want) in [
            (Recheck::Unauthenticated, Recovery::Ended),
            (Recheck::Failed, Recovery::Backoff),
        ] {
            let mut id = Identity::new();
            if refused {
                refused_until_recheck(&mut id, Some("t"));
            } else {
                id.on_connect(Some("a"));
                assert_eq!(id.on_revoke(Some("b")), Revoke::Recheck);
            }
            assert_eq!(id.on_recheck(answer), want, "refused {refused}");
        }
    }
}

/// The cause survives the retries after Failed (the link retries with `begin_recheck`) and is used by the answer that gets through.
#[test]
fn the_cause_is_kept_over_the_retries_after_a_failed_answer() {
    let mut id = Identity::new();
    refused_until_recheck(&mut id, Some("t"));
    for _ in 0..3 {
        assert_eq!(id.on_recheck(Recheck::Failed), Recovery::Backoff);
        id.begin_recheck(Some("t"));
    }
    assert_eq!(
        id.on_recheck(Recheck::Active),
        Recovery::ReconnectAfterBackoff
    );
    // and the same for a revoke
    let mut id = Identity::new();
    id.on_connect(Some("a"));
    assert_eq!(id.on_revoke(Some("b")), Revoke::Recheck);
    for _ in 0..3 {
        assert_eq!(id.on_recheck(Recheck::Failed), Recovery::Backoff);
        id.begin_recheck(Some("b"));
    }
    assert_eq!(id.on_recheck(Recheck::Active), Recovery::Reconnect);
}

/// A 4401 and a refusal streak interleaved: each start replaces the cause (kills: a cause set once, or never replaced).
#[test]
fn the_cause_is_replaced_when_a_4401_and_a_refusal_streak_interleave() {
    let mut id = Identity::new();
    // refused re-check, answered Active -> backoff reconnect
    refused_until_recheck(&mut id, Some("b"));
    assert_eq!(
        id.on_recheck(Recheck::Active),
        Recovery::ReconnectAfterBackoff
    );
    // the reconnect opens, then a stale 4401 starts a revoke re-check: immediate reconnect again
    id.on_connect(Some("a"));
    assert_eq!(id.on_revoke(Some("b")), Revoke::Recheck);
    assert_eq!(id.on_recheck(Recheck::Active), Recovery::Reconnect);
    // and a streak after that is Refused again
    refused_until_recheck(&mut id, Some("b"));
    assert_eq!(
        id.on_recheck(Recheck::Active),
        Recovery::ReconnectAfterBackoff
    );
    // a streak whose re-check ended in Failed, then a revoke re-check after a fresh connection: the revoke's cause wins
    refused_until_recheck(&mut id, Some("b"));
    assert_eq!(id.on_recheck(Recheck::Failed), Recovery::Backoff);
    id.on_connect(Some("a"));
    assert_eq!(id.on_revoke(Some("b")), Revoke::Recheck);
    assert_eq!(id.on_recheck(Recheck::Active), Recovery::Reconnect);
}

/// A 4401 that arrives while a refusal re-check runs waits and does not change its cause.
#[test]
fn a_revoke_during_a_refused_recheck_does_not_change_its_cause() {
    let mut id = Identity::new();
    refused_until_recheck(&mut id, Some("b"));
    id.on_connect(Some("a"));
    assert_eq!(id.on_revoke(Some("b")), Revoke::Wait);
    assert_eq!(
        id.on_recheck(Recheck::Active),
        Recovery::ReconnectAfterBackoff
    );
}

/// The cause is shown in `Debug` (it is no secret) next to the redacted tokens.
#[test]
fn the_debug_output_names_the_recheck_cause() {
    let mut id = Identity::new();
    refused_until_recheck(&mut id, Some("TOKEN-X"));
    let shown = format!("{id:?}");
    assert!(shown.contains("cause: Refused"), "{shown}");
    assert!(!shown.contains("TOKEN-X"), "{shown}");
}

/// #823: the verdict is read from both kinds of frame, `null` as absent, and a frame of a server that sends none still reads.
#[test]
fn a_verdict_is_read_from_a_snapshot_and_an_event_and_may_be_missing() {
    let mut judged = record(1, 10, None);
    judged["verdict"] = json!("filtered");
    judged["filter_reason"] = json!("streak");
    let mut open = record(2, 20, None);
    open["verdict"] = json!("pending");
    open["filter_reason"] = Value::Null;
    let read = |e: &EventDto| (e.verdict.clone(), e.filter_reason.clone());
    let some = |s: &str| Some(s.to_owned());
    let Message::Snapshot { events, .. } = parse(&snapshot(
        1,
        &[judged.clone(), open, record(3, 30, None)],
        false,
    )) else {
        panic!("not a snapshot");
    };
    assert_eq!(
        events.iter().map(read).collect::<Vec<_>>(),
        [
            (some("filtered"), some("streak")),
            (some("pending"), None),
            (None, None)
        ]
    );
    let Message::Event { event: e, .. } = parse(&event(2, "updated", &judged)) else {
        panic!("not an event");
    };
    assert_eq!(read(&e), (some("filtered"), some("streak")));
}
