//! Tests of the shared event socket's pure logic (#626, ADR 0007 section 9 amendment, rules S1 to S12): the group tag, the
//! channel framing and its limits, the leader's relay and replay, the follower's gate, and the election. Host only.

#![expect(
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    reason = "test code: a helper outside the #[test] fns (clippy.toml's in-test allowances do not reach it), arithmetic on small bounded numbers, and one table test with a row per hostile form"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;
use crate::api::types::EventDto;
use crate::event_stream::{MAX_SNAPSHOT_EVENTS, Session, Step};

const TAG: &str = "00112233445566ff";
const LEAD: &str = "aaaaaaaaaaaaaaaa";
const ME: &str = "bbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccc";
/// What a gate hands over when it says nothing.
const NONE: [Out; 0] = [];

const HELLO: &str =
    r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1768478400000}"#;
const RESYNC: &str = r#"{"v":1,"type":"resync","reason":"lagged"}"#;

fn record(id: u64, end: Option<i64>) -> Value {
    json!({
        "id": id, "camera": "cam-1", "kind": "person", "sources": ["onvif"],
        "started_at": 1_000 + i64::try_from(id).unwrap_or(0), "ended_at": end,
        "end_reason": end.map(|_| "stopped"), "truncated": false
    })
}

fn snapshot(seq: u64, ids: &[u64], more: bool) -> String {
    let events: Vec<Value> = ids.iter().map(|id| record(*id, None)).collect();
    json!({ "v": 1, "type": "snapshot", "seq": seq, "events": events, "more": more }).to_string()
}

fn event(seq: u64, change: &str, id: u64, end: Option<i64>) -> String {
    json!({ "v": 1, "type": "event", "seq": seq, "change": change, "event": record(id, end) })
        .to_string()
}

fn relay() -> Relay {
    Relay::new(LEAD, TAG)
}

fn decode(raw: &str) -> Envelope {
    Envelope::decode(raw, TAG).expect("an envelope of this group")
}

fn texts_to(replay: &[String], to: &str) -> Vec<String> {
    replay
        .iter()
        .filter_map(|raw| match decode(raw) {
            Envelope::Frame {
                to: Some(t), text, ..
            } if t == to => Some(text),
            _ => None,
        })
        .collect()
}

// ---- the group tag (S10) ----

#[test]
fn the_tag_is_16_lower_hex_and_differs_for_different_tokens() {
    let a = session_tag("token-a");
    let b = session_tag("token-b");
    for tag in [&a, &b] {
        assert_eq!(tag.len(), 16, "{tag}");
        assert!(is_id(tag), "{tag}");
    }
    assert_ne!(a, b);
    assert_eq!(a, session_tag("token-a"), "a pure function of the token");
    // The published FNV-1a 64 vectors: the empty input and "a".
    assert_eq!(session_tag(""), "cbf29ce484222325");
    assert_eq!(session_tag("a"), "af63dc4c8601ec8c");
}

#[test]
fn the_group_name_holds_the_tag_and_nothing_of_the_token() {
    let name = group_name(&session_tag("secret-csrf-token"));
    assert_eq!(name, format!("wardenlens.events.{}", "0bf51dc5806dafda"));
    assert!(!name.contains("secret"));
}

#[test]
fn an_id_is_exactly_16_lower_hex() {
    assert_eq!(new_id(0xdead_beef, 0x0123_4567), "deadbeef01234567");
    assert_eq!(new_id(0, 0), "0000000000000000");
    for (text, ok) in [
        ("0123456789abcdef", true),
        ("0123456789abcde", false),
        ("0123456789abcdef0", false),
        ("0123456789ABCDEF", false),
        ("0123456789abcdeg", false),
        ("", false),
        ("0123456789abcdé", false),
    ] {
        assert_eq!(is_id(text), ok, "{text:?}");
    }
}

// ---- framing (S3): every kind round-trips, every hostile form is dropped ----

fn every_kind() -> Vec<Envelope> {
    vec![
        Envelope::Join { from: ME.into() },
        Envelope::Ack {
            lead: LEAD.into(),
            to: ME.into(),
        },
        Envelope::Frame {
            lead: LEAD.into(),
            to: None,
            text: HELLO.into(),
        },
        Envelope::Frame {
            lead: LEAD.into(),
            to: Some(ME.into()),
            text: snapshot(3, &[1, 2], false),
        },
        Envelope::Beat { lead: LEAD.into() },
        Envelope::Ping { from: ME.into() },
        Envelope::Close {
            lead: LEAD.into(),
            code: 1011,
        },
    ]
}

#[test]
fn every_kind_round_trips_in_its_own_group_only() {
    for env in every_kind() {
        let raw = env.encode(TAG);
        assert_eq!(Envelope::decode(&raw, TAG), Some(env.clone()), "{raw}");
        assert_eq!(
            Envelope::decode(&raw, "ffffffffffffffff"),
            None,
            "another group's tag is dropped: {raw}"
        );
    }
}

fn base(kind: &str) -> Value {
    json!({ "v": 1, "k": kind, "s": TAG })
}

#[test]
fn hostile_and_garbled_messages_are_dropped() {
    let good_frame = || {
        let mut v = base("frame");
        v["lead"] = json!(LEAD);
        v["text"] = json!(HELLO);
        v
    };
    let with = |mut v: Value, key: &str, value: Value| {
        v[key] = value;
        v.to_string()
    };
    let without = |mut v: Value, key: &str| {
        v.as_object_mut().map(|o| o.remove(key));
        v.to_string()
    };
    let mut rows: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("not json", "{".into()),
        ("an array", "[]".into()),
        ("a string", "\"join\"".into()),
        ("null", "null".into()),
        ("a number", "7".into()),
        ("another version", with(good_frame(), "v", json!(2))),
        ("version zero", with(good_frame(), "v", json!(0))),
        ("version as text", with(good_frame(), "v", json!("1"))),
        ("no version", without(good_frame(), "v")),
        ("unknown kind", with(good_frame(), "k", json!("hello"))),
        ("kind as number", with(good_frame(), "k", json!(1))),
        ("no kind", without(good_frame(), "k")),
        ("no tag", without(good_frame(), "s")),
        (
            "foreign tag",
            with(good_frame(), "s", json!("ffffffffffffffff")),
        ),
        ("no lead", without(good_frame(), "lead")),
        ("short lead", with(good_frame(), "lead", json!("abc"))),
        (
            "upper-case lead",
            with(good_frame(), "lead", json!("AAAAAAAAAAAAAAAA")),
        ),
        ("lead as number", with(good_frame(), "lead", json!(5))),
        ("no text", without(good_frame(), "text")),
        ("text as number", with(good_frame(), "text", json!(5))),
        ("text as object", with(good_frame(), "text", json!({}))),
        ("short to", with(good_frame(), "to", json!("x"))),
        ("to as number", with(good_frame(), "to", json!(1))),
        (
            "text over the frame limit",
            with(good_frame(), "text", json!("x".repeat(MAX_TEXT + 1))),
        ),
        ("join without from", base("join").to_string()),
        (
            "join with a bad from",
            with(base("join"), "from", json!("zz")),
        ),
        ("ack without to", with(base("ack"), "lead", json!(LEAD))),
        (
            "close without code",
            with(base("close"), "lead", json!(LEAD)),
        ),
        ("close code 999", {
            let mut v = base("close");
            v["lead"] = json!(LEAD);
            v["code"] = json!(999);
            v.to_string()
        }),
        ("close code 5000", {
            let mut v = base("close");
            v["lead"] = json!(LEAD);
            v["code"] = json!(5000);
            v.to_string()
        }),
        ("close code negative", {
            let mut v = base("close");
            v["lead"] = json!(LEAD);
            v["code"] = json!(-1);
            v.to_string()
        }),
        ("close code huge", {
            let mut v = base("close");
            v["lead"] = json!(LEAD);
            v["code"] = json!(u64::MAX);
            v.to_string()
        }),
        ("close code as text", {
            let mut v = base("close");
            v["lead"] = json!(LEAD);
            v["code"] = json!("1011");
            v.to_string()
        }),
        (
            "message over the envelope limit",
            "x".repeat(MAX_ENVELOPE + 1),
        ),
    ];
    rows.push((
        "an envelope of exactly the limit that is not json",
        "x".repeat(MAX_ENVELOPE),
    ));
    rows.push((
        "a valid join padded past the envelope limit",
        format!(
            r#"{{"v":1,"k":"join","s":"{TAG}","from":"{ME}","pad":"{}"}}"#,
            "x".repeat(MAX_ENVELOPE)
        ),
    ));
    for (name, raw) in rows {
        assert_eq!(Envelope::decode(&raw, TAG), None, "{name}");
    }
}

#[test]
fn the_frame_limit_is_exact_and_an_escaped_frame_always_fits() {
    let at = |n: usize| {
        let mut v = base("frame");
        v["lead"] = json!(LEAD);
        v["text"] = json!("x".repeat(n));
        v.to_string()
    };
    assert!(Envelope::decode(&at(MAX_TEXT), TAG).is_some(), "exact");
    assert!(Envelope::decode(&at(MAX_TEXT - 1), TAG).is_some(), "-1");
    assert!(Envelope::decode(&at(MAX_TEXT + 1), TAG).is_none(), "+1");
    // The worst case of escaping: every character a control character (six bytes each).
    let worst = Envelope::Frame {
        lead: LEAD.into(),
        to: Some(ME.into()),
        text: "\u{1}".repeat(MAX_TEXT),
    }
    .encode(TAG);
    assert!(
        worst.len() <= MAX_ENVELOPE,
        "{} > {MAX_ENVELOPE}",
        worst.len()
    );
    assert!(Envelope::decode(&worst, TAG).is_some());
}

#[test]
fn unknown_fields_are_ignored_and_a_null_to_is_a_broadcast() {
    let mut v = base("frame");
    v["lead"] = json!(LEAD);
    v["text"] = json!(HELLO);
    v["to"] = Value::Null;
    v["future"] = json!({"a": 1});
    assert_eq!(
        Envelope::decode(&v.to_string(), TAG),
        Some(Envelope::Frame {
            lead: LEAD.into(),
            to: None,
            text: HELLO.into()
        })
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Arbitrary text, and well-formed envelopes with arbitrary (multibyte) components: decode never panics and a decoded
    /// frame round-trips byte for byte (P4).
    #[test]
    fn decode_survives_any_text_and_round_trips_hostile_components(
        junk in ".{0,200}",
        text in "\\PC{0,300}",
        code in 1000u16..5000,
    ) {
        let _ = Envelope::decode(&junk, TAG);
        let frame = Envelope::Frame { lead: LEAD.into(), to: None, text: text.clone() };
        prop_assert_eq!(Envelope::decode(&frame.encode(TAG), TAG), Some(frame));
        let close = Envelope::Close { lead: LEAD.into(), code };
        prop_assert_eq!(Envelope::decode(&close.encode(TAG), TAG), Some(close));
    }

    /// Every prefix of a valid envelope is dropped or equal to it (a truncation sweep).
    #[test]
    fn a_truncated_envelope_never_decodes_to_something_else(cut in 0usize..400) {
        for env in every_kind() {
            let raw = env.encode(TAG);
            let end = raw.char_indices().map(|(i, _)| i).chain(std::iter::once(raw.len())).take(cut + 1).last().unwrap_or(0);
            let part = &raw[..end];
            match Envelope::decode(part, TAG) {
                None => {}
                Some(got) => prop_assert_eq!(got, env.clone()),
            }
        }
    }
}

// ---- the leader's relay and replay (S3, S5) ----

#[test]
fn a_leader_relays_every_frame_it_receives_byte_for_byte() {
    let mut r = relay();
    let ev = event(1, "opened", 1, None);
    let health = r#"{"v":1,"type":"camera_health","camera":"c"}"#;
    for text in [HELLO, health, "not json", &snapshot(0, &[], false), &ev] {
        let raw = r.on_frame(text).expect("relayed");
        assert_eq!(
            decode(&raw),
            Envelope::Frame {
                lead: LEAD.into(),
                to: None,
                text: text.to_owned()
            },
            "{text}"
        );
    }
}

#[test]
fn a_frame_over_the_limit_is_not_relayed() {
    let mut r = relay();
    assert!(r.on_frame(&"x".repeat(MAX_TEXT)).is_some(), "exact");
    assert!(r.on_frame(&"x".repeat(MAX_TEXT + 1)).is_none(), "+1");
}

#[test]
fn a_join_before_any_hello_gets_an_ack_and_no_frame() {
    let r = relay();
    let out = r.on_join(ME);
    assert_eq!(out.len(), 1);
    assert_eq!(
        decode(&out[0]),
        Envelope::Ack {
            lead: LEAD.into(),
            to: ME.into()
        }
    );
}

#[test]
fn the_replay_of_a_synced_leader_is_hello_then_the_open_set() {
    let mut r = relay();
    r.on_frame(HELLO);
    r.on_frame(&snapshot(5, &[1, 2, 3], false));
    r.on_frame(&event(6, "closed", 2, Some(99)));
    r.on_frame(&event(7, "opened", 4, None));
    r.on_frame(&event(6, "opened", 9, None)); // a repeat: not above the model's seq
    let out = r.on_join(ME);
    assert!(matches!(decode(&out[0]), Envelope::Ack { .. }));
    let frames = texts_to(&out, ME);
    assert_eq!(frames[0], HELLO);
    let mut session = Session::new();
    let mut steps = frames
        .iter()
        .map(|f| session.on_text(f))
        .collect::<Vec<_>>();
    let Some(Step::Snapshot { open, requery }) = steps.pop() else {
        panic!("the replay ends in a complete snapshot: {steps:?}");
    };
    assert!(!requery, "a first start: the page has just listed");
    let mut ids: Vec<u64> = open.iter().map(|e| e.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, [1, 3, 4]);
    assert_eq!(session.seq(), 7);
}

/// #823: a tab that joins later learns the verdicts of the open events too.
#[test]
fn the_replay_keeps_the_verdict_of_an_open_event() {
    let mut relay = relay();
    relay.on_frame(HELLO);
    relay.on_frame(&snapshot(1, &[], false));
    relay.on_frame(
        r#"{"v":1,"type":"event","seq":2,"change":"updated","event":{"id":7,"camera":"cam-1","kind":"motion","sources":["onvif"],"started_at":10,"ended_at":null,"end_reason":null,"truncated":false,"verdict":"filtered","filter_reason":"streak"}}"#,
    );
    let mut follower = Session::new();
    follower.on_connect();
    let steps: Vec<Step> = texts_to(&relay.on_join(ME), ME)
        .iter()
        .map(|text| follower.on_text(text))
        .collect();
    let Some(Step::Snapshot { open, .. }) = steps.last() else {
        panic!("no snapshot: {steps:?}");
    };
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].verdict.as_deref(), Some("filtered"));
    assert_eq!(open[0].filter_reason.as_deref(), Some("streak"));
}

#[test]
fn the_replay_of_an_empty_open_set_is_one_empty_snapshot() {
    let mut r = relay();
    r.on_frame(HELLO);
    r.on_frame(&snapshot(0, &[], false));
    let frames = texts_to(&r.on_join(ME), ME);
    assert_eq!(frames.len(), 2, "{frames:?}");
    let mut session = Session::new();
    session.on_text(&frames[0]);
    assert_eq!(
        session.on_text(&frames[1]),
        Step::Snapshot {
            open: vec![],
            requery: false
        }
    );
}

#[test]
fn a_replay_of_a_snapshot_still_arriving_is_hello_and_the_parts_so_far() {
    let mut r = relay();
    r.on_frame(HELLO);
    let part = snapshot(9, &[1, 2], true);
    r.on_frame(&part);
    let frames = texts_to(&r.on_join(ME), ME);
    assert_eq!(frames, [HELLO.to_owned(), part]);
    // Then the rest as live frames completes the same snapshot in the joiner.
    let mut session = Session::new();
    for f in &frames {
        assert_eq!(session.on_text(f), Step::Nothing);
    }
    let Step::Snapshot { open, .. } = session.on_text(&snapshot(9, &[3], false)) else {
        panic!("complete");
    };
    assert_eq!(open.len(), 3);
}

#[test]
fn a_resync_empties_the_model_until_the_next_snapshot() {
    let mut r = relay();
    r.on_frame(HELLO);
    r.on_frame(&snapshot(5, &[1], false));
    r.on_frame(RESYNC);
    let frames = texts_to(&r.on_join(ME), ME);
    assert_eq!(
        frames,
        [HELLO.to_owned()],
        "no stale open set after a resync"
    );
    r.on_frame(&snapshot(8, &[7], false));
    let frames = texts_to(&r.on_join(ME), ME);
    let mut session = Session::new();
    let steps: Vec<Step> = frames.iter().map(|f| session.on_text(f)).collect();
    assert!(matches!(
        steps.last(),
        Some(Step::Snapshot { open, .. }) if open.len() == 1 && open[0].id == 7
    ));
}

#[test]
fn a_new_hello_starts_the_model_over() {
    let mut r = relay();
    r.on_frame(HELLO);
    r.on_frame(&snapshot(5, &[1, 2], false));
    r.on_frame(HELLO);
    assert_eq!(texts_to(&r.on_join(ME), ME), [HELLO.to_owned()]);
}

#[test]
fn events_before_a_snapshot_and_a_snapshot_before_a_hello_change_nothing() {
    let mut r = relay();
    r.on_frame(&snapshot(1, &[1], false));
    r.on_frame(&event(2, "opened", 2, None));
    assert_eq!(r.on_join(ME).len(), 1, "no hello yet: an ack only");
    r.on_frame(HELLO);
    r.on_frame(&event(2, "opened", 2, None));
    assert_eq!(texts_to(&r.on_join(ME), ME), [HELLO.to_owned()]);
}

#[test]
fn the_open_set_is_capped_like_the_session_keeps_it() {
    let mut r = relay();
    r.on_frame(HELLO);
    let ids: Vec<u64> = (1..=u64::try_from(MAX_SNAPSHOT_EVENTS + 20).unwrap_or(0)).collect();
    for (i, part) in ids.chunks(10).enumerate() {
        r.on_frame(&snapshot(100, part, (i + 1) * 10 < ids.len()));
    }
    let frames = texts_to(&r.on_join(ME), ME);
    let mut session = Session::new();
    let mut last = Step::Nothing;
    for f in &frames {
        assert!(f.len() <= MAX_TEXT, "{} bytes", f.len());
        last = session.on_text(f);
    }
    let Step::Snapshot { open, .. } = last else {
        panic!("complete");
    };
    assert_eq!(open.len(), MAX_SNAPSHOT_EVENTS);
    assert!(frames.len() > 3, "chunked: {}", frames.len());
}

#[test]
fn live_events_beyond_the_cap_are_not_kept_but_an_open_event_still_updates() {
    let mut r = relay();
    r.on_frame(HELLO);
    let ids: Vec<u64> = (1..=u64::try_from(MAX_SNAPSHOT_EVENTS).unwrap_or(0)).collect();
    for (i, part) in ids.chunks(50).enumerate() {
        r.on_frame(&snapshot(10, part, (i + 1) * 50 < ids.len()));
    }
    r.on_frame(&event(11, "opened", 9_999, None));
    r.on_frame(&event(12, "updated", 1, None));
    let frames = texts_to(&r.on_join(ME), ME);
    let mut session = Session::new();
    let mut last = Step::Nothing;
    for f in &frames {
        last = session.on_text(f);
    }
    let Step::Snapshot { open, .. } = last else {
        panic!("complete");
    };
    assert_eq!(open.len(), MAX_SNAPSHOT_EVENTS);
    // The model itself holds no more than the cap (the session would cut the excess anyway).
    let sent: usize = frames
        .iter()
        .filter_map(|f| serde_json::from_str::<Value>(f).ok())
        .filter_map(|v| v["events"].as_array().map(Vec::len))
        .sum();
    assert_eq!(
        sent, MAX_SNAPSHOT_EVENTS,
        "the replay carries the cap, no more"
    );
    assert!(
        open.iter().all(|e| e.id != 9_999),
        "the new one was left out"
    );
    assert_eq!(session.seq(), 12, "the update of a kept event applied");
}

/// S5, memory: a snapshot that never ends (a bad server) must not grow the leader's stored parts without bound, with parts
/// full of events and with empty parts alike, and a joiner still gets the same open set an unshared page keeps.
#[test]
fn an_endless_snapshot_does_not_grow_the_stored_parts_without_bound() {
    let rows: [(&str, usize); 3] = [
        ("one event per part", 1),
        ("ten events per part", 10),
        ("empty parts", 0),
    ];
    for (name, per_part) in rows {
        let mut r = relay();
        r.on_frame(HELLO);
        let mut direct = Session::new();
        direct.on_text(HELLO);
        let mut next = 1u64;
        for _ in 0..(4 * MAX_SNAPSHOT_EVENTS) {
            let ids: Vec<u64> = (next..next + u64::try_from(per_part).unwrap_or(0)).collect();
            next += u64::try_from(per_part).unwrap_or(0);
            let part = snapshot(9, &ids, true);
            r.on_frame(&part);
            direct.on_text(&part);
        }
        let frames = texts_to(&r.on_join(ME), ME);
        // Parts stop being kept when their events reach the cap (so 50 parts of ten), and at most as many parts as the cap.
        let bound = MAX_SNAPSHOT_EVENTS
            .checked_div(per_part)
            .unwrap_or(MAX_SNAPSHOT_EVENTS)
            + 2;
        assert!(
            frames.len() <= bound,
            "{name}: {} stored parts replayed, bound {bound}",
            frames.len()
        );
        // The joiner and the page of the leader end the snapshot with the same open set.
        let mut joiner = Session::new();
        for f in &frames {
            joiner.on_text(f);
        }
        let end = snapshot(9, &[], false);
        assert_eq!(joiner.on_text(&end), direct.on_text(&end), "{name}");
    }
}

#[test]
fn every_replay_part_is_within_the_part_size() {
    let mut r = relay();
    r.on_frame(HELLO);
    let ids: Vec<u64> = (1..=300).collect();
    for (i, part) in ids.chunks(10).enumerate() {
        r.on_frame(&snapshot(5, part, (i + 1) * 10 < ids.len()));
    }
    for f in texts_to(&r.on_join(ME), ME).iter().skip(1) {
        assert!(f.len() <= REPLAY_PART_BYTES, "{} bytes", f.len());
    }
}

#[test]
fn a_close_is_relayed_with_its_code() {
    for code in [1000, 1001, 1006, 1011, 1013, 4401] {
        assert_eq!(
            decode(&relay().on_close(code)),
            Envelope::Close {
                lead: LEAD.into(),
                code
            }
        );
    }
}

// ---- the follower's gate (S6, S7) ----

fn frame_to(lead: &str, to: Option<&str>, text: &str) -> String {
    Envelope::Frame {
        lead: lead.into(),
        to: to.map(str::to_owned),
        text: text.into(),
    }
    .encode(TAG)
}

fn ack(lead: &str, to: &str) -> String {
    Envelope::Ack {
        lead: lead.into(),
        to: to.into(),
    }
    .encode(TAG)
}

fn gate() -> Gate {
    Gate::new(TAG, ME)
}

fn texts(out: &[Out]) -> Vec<&str> {
    out.iter()
        .filter_map(|o| match o {
            Out::Text(t) => Some(t.as_str()),
            Out::Close(_) => None,
        })
        .collect()
}

#[test]
fn nothing_reaches_the_page_before_a_hello() {
    let mut g = gate();
    assert_eq!(g.on_message(&ack(LEAD, ME)), NONE);
    for text in [
        snapshot(1, &[1], false),
        event(2, "opened", 2, None),
        RESYNC.to_owned(),
    ] {
        assert_eq!(g.on_message(&frame_to(LEAD, None, &text)), NONE, "{text}");
        assert_eq!(
            g.on_message(&frame_to(LEAD, Some(ME), &text)),
            NONE,
            "{text}"
        );
    }
    let out = g.on_message(&frame_to(LEAD, Some(ME), HELLO));
    assert_eq!(texts(&out), [HELLO]);
    let out = g.on_message(&frame_to(LEAD, None, &event(3, "opened", 3, None)));
    assert_eq!(texts(&out), [event(3, "opened", 3, None)]);
}

#[test]
fn a_broadcast_hello_starts_a_follower_that_joined_before_the_leader_synced() {
    let mut g = gate();
    assert_eq!(g.on_message(&ack(LEAD, ME)), NONE);
    assert!(g.acked());
    let out = g.on_message(&frame_to(LEAD, None, HELLO));
    assert_eq!(texts(&out), [HELLO]);
}

#[test]
fn frames_for_another_follower_and_another_leader_are_ignored() {
    let mut g = gate();
    g.on_message(&ack(LEAD, ME));
    g.on_message(&frame_to(LEAD, Some(ME), HELLO));
    assert_eq!(g.on_message(&frame_to(LEAD, Some(OTHER), "{}")), NONE);
    assert_eq!(g.on_message(&ack(LEAD, OTHER)), NONE);
    let stray = frame_to("dddddddddddddddd", None, &event(4, "opened", 4, None));
    assert_eq!(g.on_message(&stray), NONE, "a frame of another leader");
    assert_eq!(
        g.on_message(
            &Envelope::Close {
                lead: "dddddddddddddddd".into(),
                code: 1011
            }
            .encode(TAG)
        ),
        NONE,
        "a close of another leader"
    );
    assert_eq!(
        g.on_message(&Envelope::Join { from: OTHER.into() }.encode(TAG)),
        NONE
    );
    assert!(!matches!(
        g.on_message(&frame_to(LEAD, None, "{}")).as_slice(),
        []
    ));
}

#[test]
fn an_ack_for_another_follower_does_not_count_as_ours() {
    let mut g = gate();
    assert_eq!(g.on_message(&ack(LEAD, OTHER)), NONE);
    assert!(!g.acked());
    g.on_message(&ack(LEAD, ME));
    assert!(g.acked());
}

#[test]
fn a_targeted_frame_that_is_not_a_hello_does_not_bind_a_leader() {
    let mut g = gate();
    assert_eq!(
        g.on_message(&frame_to(OTHER, Some(ME), &snapshot(1, &[], false))),
        NONE
    );
    g.on_message(&ack(LEAD, ME));
    assert_eq!(
        texts(&g.on_message(&frame_to(LEAD, Some(ME), HELLO))),
        [HELLO]
    );
}

#[test]
fn a_follower_that_has_an_ack_ignores_a_second_leader() {
    let mut g = gate();
    g.on_message(&ack(LEAD, ME));
    g.on_message(&ack("dddddddddddddddd", ME));
    let out = g.on_message(&frame_to("dddddddddddddddd", Some(ME), HELLO));
    assert_eq!(out, NONE, "the first leader that acked is the leader");
    let out = g.on_message(&frame_to(LEAD, Some(ME), HELLO));
    assert_eq!(texts(&out), [HELLO]);
}

#[test]
fn a_close_of_the_leader_is_handed_over_once_and_then_nothing_passes() {
    let mut g = gate();
    g.on_message(&ack(LEAD, ME));
    g.on_message(&frame_to(LEAD, Some(ME), HELLO));
    let close = Envelope::Close {
        lead: LEAD.into(),
        code: 1011,
    }
    .encode(TAG);
    assert_eq!(g.on_message(&close), [Out::Close(1011)]);
    assert_eq!(g.on_message(&close), NONE, "one close per connection");
    assert_eq!(
        g.on_message(&frame_to(LEAD, None, &event(9, "opened", 9, None))),
        NONE
    );
    assert_eq!(g.on_lock_released(), None, "and the takeover adds none");
}

#[test]
fn a_close_before_any_leader_is_known_is_not_ours() {
    let mut g = gate();
    let close = Envelope::Close {
        lead: LEAD.into(),
        code: 1011,
    }
    .encode(TAG);
    assert_eq!(g.on_message(&close), NONE, "a stale leader's close");
    g.on_message(&ack("dddddddddddddddd", ME));
    assert_eq!(g.on_message(&close), NONE, "another leader's close");
}

#[test]
fn takeover_hands_the_page_one_close_1001_and_then_nothing() {
    let mut g = gate();
    g.on_message(&ack(LEAD, ME));
    g.on_message(&frame_to(LEAD, Some(ME), HELLO));
    assert_eq!(g.on_lock_released(), Some(Out::Close(CLOSE_LEADER_GONE)));
    assert_eq!(CLOSE_LEADER_GONE, 1001);
    assert_eq!(g.on_lock_released(), None);
    assert_eq!(
        g.on_message(&frame_to(LEAD, None, &event(9, "opened", 9, None))),
        NONE
    );
    // The same when the leader's own close arrives after the lock: one close only.
    let mut g = gate();
    g.on_message(&ack(LEAD, ME));
    assert_eq!(g.on_lock_released(), Some(Out::Close(1001)));
    let close = Envelope::Close {
        lead: LEAD.into(),
        code: 1001,
    }
    .encode(TAG);
    assert_eq!(g.on_message(&close), NONE);
}

#[test]
fn another_groups_messages_never_pass_the_gate() {
    let mut g = Gate::new("ffffffffffffffff", ME);
    // Everything below is a perfect message of the group TAG.
    for raw in [
        ack(LEAD, ME),
        frame_to(LEAD, Some(ME), HELLO),
        frame_to(LEAD, None, HELLO),
        Envelope::Close {
            lead: LEAD.into(),
            code: 4401,
        }
        .encode(TAG),
    ] {
        assert_eq!(g.on_message(&raw), NONE, "{raw}");
    }
    assert!(!g.acked());
}

// ---- consistency: a joiner at any point ends where an unshared page ends (S5) ----

/// A page's open set as `Step`s change it: a snapshot replaces it, an event inserts or removes.
fn apply(set: &mut BTreeMap<u64, EventDto>, step: &Step) {
    match step {
        Step::Nothing => {}
        Step::Snapshot { open, .. } => {
            set.clear();
            set.extend(open.iter().map(|e| (e.id, e.clone())));
        }
        Step::Event(e) if e.ended_at.is_none() => {
            set.insert(e.id, e.clone());
        }
        Step::Event(e) => {
            set.remove(&e.id);
        }
    }
}

fn arb_stream() -> impl Strategy<Value = Vec<String>> {
    // A valid server stream: hello, a snapshot of 1 to 3 parts, then events with rising seq, a resync with its snapshot
    // now and then, and frames the page ignores.
    let ids = proptest::collection::vec(1u64..40, 0..6);
    let ops = proptest::collection::vec((0u8..6, 1u64..40, any::<bool>()), 0..24);
    (ids, 1usize..4, ops).prop_map(|(open, parts, ops)| {
        let mut out = vec![HELLO.to_owned()];
        let mut seq = 10u64;
        let chunk = open.len().div_ceil(parts).max(1);
        let pieces: Vec<&[u64]> = if open.is_empty() {
            vec![&[]]
        } else {
            open.chunks(chunk).collect()
        };
        for (i, part) in pieces.iter().enumerate() {
            out.push(snapshot(seq, part, i + 1 < pieces.len()));
        }
        for (op, id, flag) in ops {
            seq += 1;
            match op {
                0 | 1 => out.push(event(seq, "opened", id, None)),
                2 => out.push(event(seq, "updated", id, None)),
                3 => out.push(event(seq, "closed", id, Some(5_000))),
                4 => out.push(r#"{"v":1,"type":"camera_health","camera":"c"}"#.to_owned()),
                _ if flag => {
                    out.push(RESYNC.to_owned());
                    out.push(snapshot(seq, &[id], false));
                }
                _ => out.push(event(seq.saturating_sub(3), "opened", id, None)), // stale
            }
        }
        out
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// A follower that joins after any prefix of the stream, then sees the rest, holds the same open set as a page that saw
    /// the whole stream, and its sequence number agrees (S5, TEST-9 over every join point). The follower's channel is open
    /// from `open_at` on, before the leader reads its `join` (S6): the leader's broadcast frames in between reach it before
    /// its `ack`, and it must drop them (the replay carries them), so the page sees one `hello` and every frame once.
    #[test]
    fn a_follower_joining_at_any_point_agrees_with_an_unshared_page(
        stream in arb_stream(),
        at in 0usize..40,
        back in 0usize..6,
    ) {
        let at = at.min(stream.len());
        let open_at = at.saturating_sub(back);
        let mut direct = Session::new();
        let mut want = BTreeMap::new();
        for f in &stream {
            apply(&mut want, &direct.on_text(f));
        }

        let mut leader = relay();
        let mut follower = Session::new();
        let mut got = BTreeMap::new();
        let mut g = gate();
        let mut hellos = 0usize;
        for f in &stream[..open_at] {
            leader.on_frame(f);
        }
        let mut feed = |raws: Vec<String>, g: &mut Gate, follower: &mut Session, got: &mut BTreeMap<u64, EventDto>| {
            for raw in raws {
                for out in g.on_message(&raw) {
                    if let Out::Text(t) = out {
                        hellos += usize::from(t == HELLO);
                        apply(got, &follower.on_text(&t));
                    }
                }
            }
        };
        for f in &stream[open_at..at] {
            let raw = leader.on_frame(f).expect("relayed");
            feed(vec![raw], &mut g, &mut follower, &mut got);
        }
        feed(leader.on_join(ME), &mut g, &mut follower, &mut got);
        for f in &stream[at..] {
            let raw = leader.on_frame(f).expect("relayed");
            feed(vec![raw], &mut g, &mut follower, &mut got);
        }
        prop_assert_eq!(&got, &want, "joined after {} of {}, opened at {}", at, stream.len(), open_at);
        prop_assert!(g.acked(), "joined after {at}, opened at {open_at}");
        prop_assert!(hellos <= 1, "{hellos} hellos: joined after {at}, opened at {open_at}");
        if follower.synced() {
            prop_assert_eq!(follower.seq(), direct.seq());
        }
    }
}

/// S9: the follower's second connection (after the leader's loss) carries `requery`, the first one does not.
#[test]
fn a_follower_requeries_after_the_leader_is_lost() {
    let mut leader = relay();
    leader.on_frame(HELLO);
    leader.on_frame(&snapshot(5, &[1], false));
    let mut session = Session::new();
    let mut g = gate();
    let mut requeries = Vec::new();
    for raw in leader.on_join(ME) {
        for out in g.on_message(&raw) {
            if let Out::Text(t) = out
                && let Step::Snapshot { requery, .. } = session.on_text(&t)
            {
                requeries.push(requery);
            }
        }
    }
    assert_eq!(requeries, [false]);
    // The leader goes; the page reconnects (`on_connect`) and joins the next leader.
    assert_eq!(g.on_lock_released(), Some(Out::Close(1001)));
    session.on_connect();
    let mut next = Relay::new("dddddddddddddddd", TAG);
    next.on_frame(HELLO);
    next.on_frame(&snapshot(1, &[1, 2], false));
    let mut g = gate();
    for raw in next.on_join(ME) {
        for out in g.on_message(&raw) {
            if let Out::Text(t) = out
                && let Step::Snapshot { requery, open } = session.on_text(&t)
            {
                assert_eq!(open.len(), 2);
                requeries.push(requery);
            }
        }
    }
    assert_eq!(requeries, [false, true]);
}

// ---- the election (S1, S8, S11) ----

#[test]
fn a_tab_without_the_apis_or_a_token_opens_its_own_socket() {
    for (apis, token) in [(false, true), (true, false), (false, false)] {
        let (e, act) = Election::start(apis, token);
        assert_eq!(e.mode(), Mode::Direct, "apis {apis} token {token}");
        assert_eq!(act, Act::OpenDirect);
    }
    let (e, act) = Election::start(true, true);
    assert_eq!(e.mode(), Mode::Electing);
    assert_eq!(act, Act::None);
}

#[test]
fn the_lock_answer_decides_leader_or_follower() {
    let (mut e, _) = Election::start(true, true);
    assert_eq!(e.on_lock_answer(true), Act::StartSocket);
    assert_eq!(e.mode(), Mode::Leader);
    let (mut e, _) = Election::start(true, true);
    assert_eq!(e.on_lock_answer(false), Act::Join);
    assert_eq!(e.mode(), Mode::Following);
    // An answer after the end, or a second one, does nothing.
    assert_eq!(e.on_lock_answer(true), Act::None);
    assert_eq!(e.mode(), Mode::Following);
}

#[test]
fn a_rejected_lock_request_falls_back_to_a_socket_of_its_own() {
    let (mut e, _) = Election::start(true, true);
    assert_eq!(e.on_lock_failed(), Act::OpenDirect);
    assert_eq!(e.mode(), Mode::Direct);
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(true);
    assert_eq!(e.on_lock_failed(), Act::None, "a leader keeps its role");
    assert_eq!(e.mode(), Mode::Leader);
}

#[test]
fn a_follower_without_an_ack_falls_back_after_the_timeout_and_one_with_an_ack_stays() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    assert_eq!(e.on_join_timeout(), Act::OpenDirect);
    assert_eq!(e.mode(), Mode::Direct);
    assert_eq!(e.on_join_timeout(), Act::None, "once");

    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    e.on_ack();
    assert_eq!(e.on_join_timeout(), Act::None);
    assert_eq!(e.mode(), Mode::Following);
    assert_eq!(JOIN_TIMEOUT_MS, 3_000);

    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(true);
    assert_eq!(e.on_join_timeout(), Act::None, "a leader has no join");
}

#[test]
fn the_queued_lock_grant_ends_a_follower_and_nobody_else() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    assert_eq!(e.on_queued_grant(), Act::LeaderGone);
    assert_eq!(e.mode(), Mode::LeaderGone);
    assert_eq!(e.on_queued_grant(), Act::None, "once");
    for setup in [true, false] {
        let (mut e, _) = Election::start(true, true);
        if setup {
            e.on_lock_answer(true);
        }
        assert_eq!(e.on_queued_grant(), Act::None);
        assert_ne!(e.mode(), Mode::LeaderGone);
    }
}

#[test]
fn the_leaders_close_ends_a_follower_and_nobody_else() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    assert_eq!(e.on_leader_close(), Act::Abort);
    assert_eq!(e.mode(), Mode::Ended);
    assert_eq!(e.on_leader_close(), Act::None, "once");
    for mode in [Mode::Electing, Mode::Leader, Mode::Direct] {
        let mut e = Election::in_mode(mode);
        assert_eq!(e.on_leader_close(), Act::None, "{mode:?}");
        assert_eq!(e.mode(), mode);
    }
    assert_eq!(LEADER_GONE_GRACE_MS, 200);
}

#[test]
fn a_leader_ends_when_its_socket_closes_and_a_follower_does_not() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(true);
    assert_eq!(e.on_socket_closed(), Act::ReleaseLock);
    assert_eq!(e.mode(), Mode::Ended);
    assert_eq!(e.on_socket_closed(), Act::None);
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    assert_eq!(e.on_socket_closed(), Act::None);
    assert_eq!(e.mode(), Mode::Following);
}

#[test]
fn dropping_releases_what_the_role_holds() {
    let table = [
        (Mode::Electing, Act::Abort),
        (Mode::Leader, Act::ReleaseLock),
        (Mode::Following, Act::Abort),
        (Mode::LeaderGone, Act::Abort),
        (Mode::Direct, Act::None),
        (Mode::Ended, Act::None),
    ];
    for (mode, want) in table {
        let mut e = Election::in_mode(mode);
        assert_eq!(e.on_drop(), want, "{mode:?}");
        assert_eq!(e.on_drop(), Act::None, "{mode:?} twice");
        assert_eq!(e.mode(), Mode::Ended);
    }
}

#[test]
fn nothing_happens_to_an_ended_election() {
    let mut e = Election::in_mode(Mode::Ended);
    assert_eq!(e.on_lock_answer(true), Act::None);
    assert_eq!(e.on_lock_failed(), Act::None);
    assert_eq!(e.on_join_timeout(), Act::None);
    assert_eq!(e.on_queued_grant(), Act::None);
    assert_eq!(e.on_socket_closed(), Act::None);
    e.on_ack();
    assert_eq!(e.mode(), Mode::Ended);
}

// ---- S12: whichever order the browser delivers the grant and the close in, the channel is released ----

/// The channel is held (so something must close it) exactly in these modes.
fn holds_the_channel(mode: Mode) -> bool {
    matches!(mode, Mode::Following | Mode::LeaderGone)
}

#[test]
fn a_queued_grant_then_the_leaders_close_still_releases_the_channel() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    assert_eq!(e.on_queued_grant(), Act::LeaderGone);
    // The leader's real close arrives inside the grace period: the channel must go now.
    assert_eq!(e.on_leader_close(), Act::Abort);
    assert_eq!(e.mode(), Mode::Ended);
    // The grace timer then finds nothing to do.
    assert_eq!(e.on_grace_over(), Act::None);
    assert_eq!(e.on_drop(), Act::None, "released once");
}

#[test]
fn the_leaders_close_then_a_queued_grant_releases_the_channel_once() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    assert_eq!(e.on_leader_close(), Act::Abort);
    assert_eq!(e.on_queued_grant(), Act::None);
    assert_eq!(e.on_grace_over(), Act::None);
}

#[test]
fn a_drop_during_the_grace_period_releases_the_channel() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    e.on_queued_grant();
    assert_eq!(e.on_drop(), Act::Abort);
    assert_eq!(e.on_grace_over(), Act::None, "the timer after the drop");
    assert_eq!(e.on_drop(), Act::None);
}

#[test]
fn the_grace_period_running_out_releases_the_channel_once() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    e.on_queued_grant();
    assert_eq!(e.on_grace_over(), Act::Abort);
    assert_eq!(e.mode(), Mode::Ended);
    assert_eq!(e.on_grace_over(), Act::None);
}

type Event = (&'static str, fn(&mut Election) -> Act);

/// TEST-9: every event in every mode. A mode that holds the channel and meets an event that ends the connection (the leader's
/// close, the grace running out, a drop) must say Abort; one that holds nothing never does. The silence ends a connection too,
/// but only an acked follower that has pinged without an answer: that one is `a_ping_with_no_answer_by_the_deadline_...`
/// (`Silent`: the glue closes the channel on it like on an `Abort`), and `silence_ends_only_an_acked_follower` has every other
/// mode.
#[test]
fn every_event_that_ends_a_connection_releases_the_channel_in_every_mode() {
    let modes = [
        Mode::Electing,
        Mode::Leader,
        Mode::Following,
        Mode::LeaderGone,
        Mode::Direct,
        Mode::Ended,
    ];
    let events: [Event; 3] = [
        ("the leader's close", Election::on_leader_close),
        ("the grace period over", Election::on_grace_over),
        ("a drop", Election::on_drop),
    ];
    for mode in modes {
        for (name, event) in events {
            let mut e = Election::in_mode(mode);
            let act = event(&mut e);
            let ends_following = match name {
                "the grace period over" => mode == Mode::LeaderGone,
                _ => holds_the_channel(mode),
            };
            let drop_extra = name == "a drop" && mode == Mode::Electing;
            assert_eq!(
                act == Act::Abort,
                ends_following || drop_extra,
                "{name} in {mode:?}: {act:?}"
            );
        }
    }
}

// ---- S13: the leader's beat and the follower's silence check ----

#[test]
fn a_beat_is_one_small_message_of_the_leader() {
    let r = relay();
    let raw = r.on_beat();
    assert_eq!(
        Envelope::decode(&raw, TAG),
        Some(Envelope::Beat { lead: LEAD.into() })
    );
    assert!(raw.len() < 120, "{raw}");
    assert_eq!(BEAT_INTERVAL_MS, 5_000);
    assert_eq!(LEADER_SILENCE_MS, 20_000);
    let beat_ms = u64::try_from(BEAT_INTERVAL_MS).unwrap_or(u64::MAX);
    assert!(
        LEADER_SILENCE_MS > 3 * beat_ms,
        "a missed beat or two is not silence"
    );
}

fn beat(lead: &str) -> String {
    Envelope::Beat { lead: lead.into() }.encode(TAG)
}

#[test]
fn only_a_message_of_the_bound_leader_counts_as_heard() {
    let mut g = gate();
    assert!(!g.take_heard());
    // Nothing is heard from a leader that has not acked: broadcast frames and beats are dropped.
    g.on_message(&beat(LEAD));
    g.on_message(&frame_to(LEAD, None, HELLO));
    assert!(!g.take_heard());
    g.on_message(&ack(LEAD, OTHER));
    assert!(!g.take_heard(), "an ack for another follower");
    g.on_message(&ack(LEAD, ME));
    assert!(g.take_heard(), "our ack");
    assert!(!g.take_heard(), "read once");
    // Each kind of the bound leader counts, whoever it is addressed to; another leader's does not.
    for raw in [
        beat(LEAD),
        frame_to(LEAD, None, &event(2, "opened", 2, None)),
        frame_to(LEAD, Some(OTHER), "{}"),
        frame_to(LEAD, Some(ME), HELLO),
    ] {
        g.on_message(&raw);
        assert!(g.take_heard(), "{raw}");
    }
    for raw in [
        beat("dddddddddddddddd"),
        frame_to("dddddddddddddddd", None, HELLO),
        Envelope::Join { from: OTHER.into() }.encode(TAG),
        "not json".to_owned(),
    ] {
        g.on_message(&raw);
        assert!(!g.take_heard(), "{raw}");
    }
}

/// An acked follower of a leader it last heard at `heard` (monotonic milliseconds).
fn acked_follower(heard: u64) -> Election {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    e.on_ack();
    e.on_heard(heard);
    e
}

fn deadline() -> u64 {
    u64::try_from(PING_DEADLINE_MS).unwrap_or(u64::MAX)
}

#[test]
fn an_acked_follower_that_hears_nothing_for_the_silence_probes_and_stays() {
    let mut now = 1_000_000u64;
    let mut e = acked_follower(now);
    // Steady beats keep it quiet.
    for _ in 0..10 {
        now += u64::try_from(BEAT_INTERVAL_MS).unwrap_or(0);
        e.on_heard(now);
        assert_eq!(e.on_tick(now), Act::None);
        assert!(!e.probing());
    }
    // One millisecond short of the limit, nothing; at the limit, a probe, once, and the follower is still following.
    assert_eq!(e.on_tick(now + LEADER_SILENCE_MS - 1), Act::None);
    assert_eq!(e.on_tick(now + LEADER_SILENCE_MS), Act::Probe);
    assert!(e.probing());
    assert_eq!(e.mode(), Mode::Following);
    assert_eq!(
        e.on_tick(now + LEADER_SILENCE_MS + 1),
        Act::None,
        "one ping, not one per tick"
    );
}

#[test]
fn a_message_after_the_ping_keeps_the_follower_and_starts_the_count_over() {
    let mut e = acked_follower(0);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS), Act::Probe);
    // The answer comes one millisecond before the deadline.
    e.on_heard(LEADER_SILENCE_MS + deadline() - 1);
    assert!(!e.probing());
    assert_eq!(e.on_tick(LEADER_SILENCE_MS + deadline()), Act::None);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS + deadline() + 5_000), Act::None);
    assert_eq!(e.mode(), Mode::Following);
    // The count restarts from that message, and the next silence probes again.
    let heard = LEADER_SILENCE_MS + deadline() - 1;
    assert_eq!(e.on_tick(heard + LEADER_SILENCE_MS - 1), Act::None);
    assert_eq!(e.on_tick(heard + LEADER_SILENCE_MS), Act::Probe);
}

#[test]
fn a_ping_with_no_answer_by_the_deadline_makes_the_leader_gone_once() {
    let mut e = acked_follower(0);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS), Act::Probe);
    // The deadline is measured from the ping (not from the last message): one millisecond short, nothing; at it, Silent.
    assert_eq!(e.on_tick(LEADER_SILENCE_MS + deadline() - 1), Act::None);
    assert_eq!(e.mode(), Mode::Following);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS + deadline()), Act::Silent);
    assert_eq!(e.mode(), Mode::Ended);
    assert_eq!(e.on_tick(u64::MAX), Act::None, "once");
    assert_eq!(e.on_queued_grant(), Act::None);
    assert_eq!(e.on_drop(), Act::None);
}

#[test]
fn the_deadline_is_not_the_silence_and_not_the_join_timeout() {
    assert_eq!(PING_DEADLINE_MS, 4_000);
    assert_ne!(PING_DEADLINE_MS, JOIN_TIMEOUT_MS, "the timers differ");
    assert_ne!(PING_DEADLINE_MS, BEAT_INTERVAL_MS);
    assert!(deadline() < LEADER_SILENCE_MS);
}

#[test]
fn a_heard_time_after_the_ping_never_makes_the_leader_gone() {
    let mut e = acked_follower(0);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS), Act::Probe);
    // A clock that went backwards: the tick is before the ping.
    assert_eq!(e.on_tick(0), Act::None);
    assert_eq!(e.mode(), Mode::Following);
}

#[test]
fn the_silence_clock_starts_at_the_first_tick_after_the_ack_when_nothing_was_timed() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    e.on_ack();
    assert_eq!(e.on_tick(5_000_000), Act::None, "starts the clock");
    assert_eq!(e.on_tick(5_000_000 + LEADER_SILENCE_MS - 1), Act::None);
    assert_eq!(e.on_tick(5_000_000 + LEADER_SILENCE_MS), Act::Probe);
}

#[test]
fn silence_ends_only_an_acked_follower() {
    for mode in [
        Mode::Electing,
        Mode::Leader,
        Mode::LeaderGone,
        Mode::Direct,
        Mode::Ended,
    ] {
        let mut e = Election::in_mode(mode);
        assert_eq!(e.on_tick(0), Act::None);
        assert_eq!(e.on_tick(u64::MAX), Act::None, "{mode:?}");
        assert!(!e.probing(), "{mode:?}");
        assert_eq!(e.mode(), mode);
    }
    // A follower with no ack waits on the join timer (S4), not on the silence.
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(false);
    assert_eq!(e.on_tick(0), Act::None);
    assert_eq!(e.on_tick(u64::MAX), Act::None);
    assert_eq!(e.mode(), Mode::Following);
    e.on_heard(0);
    assert_eq!(
        e.on_tick(u64::MAX),
        Act::None,
        "heard before any ack is not timed"
    );
}

#[test]
fn the_silence_hands_the_page_one_close_1001() {
    let mut g = gate();
    g.on_message(&ack(LEAD, ME));
    assert_eq!(g.on_silence(), Some(Out::Close(CLOSE_LEADER_GONE)));
    assert_eq!(g.on_silence(), None);
    assert_eq!(g.on_lock_released(), None);
    assert_eq!(g.on_message(&frame_to(LEAD, None, HELLO)), NONE);
}

#[test]
fn a_leader_ends_when_its_page_freezes_and_nobody_else_does() {
    let (mut e, _) = Election::start(true, true);
    e.on_lock_answer(true);
    assert_eq!(e.on_freeze(), Act::ReleaseLock);
    assert_eq!(e.mode(), Mode::Ended);
    assert_eq!(e.on_freeze(), Act::None, "once");
    for mode in [
        Mode::Electing,
        Mode::Following,
        Mode::LeaderGone,
        Mode::Direct,
    ] {
        let mut e = Election::in_mode(mode);
        assert_eq!(e.on_freeze(), Act::None, "{mode:?}");
        assert_eq!(e.mode(), mode);
    }
}

// ---- S6: a follower binds only on an ack addressed to it ----

#[test]
fn a_broadcast_frame_before_the_ack_is_dropped_for_every_kind_of_frame() {
    let frames = [
        ("hello", HELLO.to_owned()),
        ("snapshot", snapshot(4, &[1], false)),
        ("event", event(5, "opened", 2, None)),
        ("resync", RESYNC.to_owned()),
        ("junk", "{".to_owned()),
    ];
    for (name, text) in frames {
        for to in [None, Some(ME)] {
            let mut g = gate();
            assert_eq!(g.on_message(&frame_to(LEAD, to, &text)), NONE, "{name}");
            assert!(!g.acked(), "{name}");
            assert!(!g.take_heard(), "{name}");
            // The ack that follows binds the same leader, and the replay starts the page with exactly one hello.
            assert_eq!(g.on_message(&ack(LEAD, ME)), NONE);
            assert!(g.acked(), "{name}");
            let out = g.on_message(&frame_to(LEAD, Some(ME), HELLO));
            assert_eq!(texts(&out), [HELLO], "{name}");
        }
    }
    // A close of the leader before the ack is not ours either.
    let mut g = gate();
    let close = Envelope::Close {
        lead: LEAD.into(),
        code: 1011,
    }
    .encode(TAG);
    assert_eq!(g.on_message(&close), NONE);
}

#[test]
fn a_leader_that_acks_after_a_broadcast_hello_serves_the_follower_once() {
    let mut leader = relay();
    let mut g = gate();
    let mut session = Session::new();
    let mut hellos = 0;
    let live = leader.on_frame(HELLO).expect("relayed");
    let live2 = leader.on_frame(&snapshot(7, &[1], false)).expect("relayed");
    let mut raws = vec![live, live2];
    raws.extend(leader.on_join(ME));
    raws.push(
        leader
            .on_frame(&event(8, "opened", 2, None))
            .expect("relayed"),
    );
    let mut last = Step::Nothing;
    for raw in raws {
        for out in g.on_message(&raw) {
            if let Out::Text(t) = out {
                hellos += usize::from(t == HELLO);
                let step = session.on_text(&t);
                if !matches!(step, Step::Nothing) {
                    last = step;
                }
            }
        }
    }
    assert_eq!(hellos, 1);
    assert!(g.acked());
    assert!(matches!(last, Step::Event(_)), "{last:?}");
    assert_eq!(session.seq(), 8);
}

// ---- S14: a dropped leader's hold, parked for the next connection of the tab ----

#[test]
fn a_parked_hold_goes_to_the_next_connection_of_the_group_only() {
    let mut p: Parking<u32> = Parking::new();
    assert!(p.is_empty());
    let (id, older) = p.park("g1", 11);
    assert_eq!(older, None);
    assert_eq!(p.adopt("g2"), None, "another group");
    assert_eq!(p.len(), 1);
    assert_eq!(p.adopt("g1"), Some(11));
    assert_eq!(p.adopt("g1"), None, "once");
    assert_eq!(
        p.expire(id),
        None,
        "a hold that was taken over is not let go by its timer"
    );
    assert!(p.is_empty());
}

#[test]
fn a_parked_hold_nobody_takes_is_let_go_by_its_own_timer_only() {
    let mut p: Parking<u32> = Parking::new();
    let (first, _) = p.park("g1", 1);
    // A second hold of the group replaces the first, which is let go at once.
    let (second, older) = p.park("g1", 2);
    assert_eq!(older, Some(1));
    assert_ne!(first, second);
    assert_eq!(p.expire(first), None, "the first timer finds nothing");
    assert_eq!(p.len(), 1);
    assert_eq!(p.expire(second), Some(2));
    assert_eq!(p.expire(second), None, "once");
    // After an adoption and a new parking, the old timer does not release the new hold.
    let (a, _) = p.park("g1", 3);
    assert_eq!(p.adopt("g1"), Some(3));
    let (b, _) = p.park("g1", 4);
    assert_eq!(p.expire(a), None);
    assert_eq!(p.expire(b), Some(4));
    assert_eq!(PARK_MS, 250);
    const { assert!(PARK_MS < 500) };
}

#[test]
fn a_beat_with_a_bad_lead_is_dropped() {
    let rows = [
        json!({ "v": 1, "k": "beat", "s": TAG }),
        json!({ "v": 1, "k": "beat", "s": TAG, "lead": "short" }),
        json!({ "v": 1, "k": "beat", "s": TAG, "lead": LEAD.to_uppercase() }),
        json!({ "v": 1, "k": "beat", "s": TAG, "lead": 7 }),
        json!({ "v": 2, "k": "beat", "s": TAG, "lead": LEAD }),
        json!({ "v": 1, "k": "beat", "s": "ffffffffffffffff", "lead": LEAD }),
    ];
    for row in rows {
        assert_eq!(Envelope::decode(&row.to_string(), TAG), None, "{row}");
    }
    let ok = json!({ "v": 1, "k": "beat", "s": TAG, "lead": LEAD, "extra": [1] });
    assert_eq!(
        Envelope::decode(&ok.to_string(), TAG),
        Some(Envelope::Beat { lead: LEAD.into() })
    );
}

// ---- S13: the ping (a follower's question) and the leader's answer ----

#[test]
fn a_ping_with_a_bad_from_is_dropped_and_extra_fields_do_not_change_its_kind() {
    let rows = [
        json!({ "v": 1, "k": "ping", "s": TAG }),
        json!({ "v": 1, "k": "ping", "s": TAG, "from": "short" }),
        json!({ "v": 1, "k": "ping", "s": TAG, "from": ME.to_uppercase() }),
        json!({ "v": 1, "k": "ping", "s": TAG, "from": 7 }),
        json!({ "v": 1, "k": "ping", "s": TAG, "from": null }),
        json!({ "v": 1, "k": "ping", "s": TAG, "lead": LEAD }),
        json!({ "v": 2, "k": "ping", "s": TAG, "from": ME }),
        json!({ "v": 1, "k": "ping", "s": "ffffffffffffffff", "from": ME }),
    ];
    for row in rows {
        assert_eq!(Envelope::decode(&row.to_string(), TAG), None, "{row}");
    }
    let padded = format!(
        r#"{{"v":1,"k":"ping","s":"{TAG}","from":"{ME}","pad":"{}"}}"#,
        "x".repeat(MAX_ENVELOPE)
    );
    assert_eq!(Envelope::decode(&padded, TAG), None, "over the limit");
    let ok = json!({ "v": 1, "k": "ping", "s": TAG, "from": ME, "lead": LEAD, "to": OTHER, "text": HELLO });
    assert_eq!(
        Envelope::decode(&ok.to_string(), TAG),
        Some(Envelope::Ping { from: ME.into() })
    );
}

/// TEST-9: every kind of message the leader's handler can be handed, with the answer it must give.
#[test]
fn the_leaders_handler_answers_a_join_with_a_replay_a_ping_with_one_beat_and_nothing_else() {
    let mut r = relay();
    r.on_frame(HELLO);
    r.on_frame(&snapshot(5, &[1], false));
    for env in every_kind() {
        let answers = r.on_channel_message(&env.encode(TAG));
        match env {
            Envelope::Join { ref from } => {
                assert_eq!(answers, r.on_join(from), "a join");
                assert!(answers.len() >= 3, "ack, hello and the snapshot");
            }
            Envelope::Ping { .. } => {
                assert_eq!(answers, vec![r.on_beat()], "a ping: one beat, broadcast");
                assert_eq!(decode(&answers[0]), Envelope::Beat { lead: LEAD.into() });
            }
            ref other => assert!(answers.is_empty(), "{other:?}: {answers:?}"),
        }
    }
    // Hostile or foreign messages get nothing, even a well-formed ping of another group.
    let foreign = Envelope::Ping { from: ME.into() }.encode("ffffffffffffffff");
    for raw in [
        foreign.as_str(),
        "not json",
        "",
        r#"{"v":1,"k":"ping","s":"00112233445566ff","from":"x"}"#,
    ] {
        assert!(r.on_channel_message(raw).is_empty(), "{raw}");
    }
}

#[test]
fn a_follower_ignores_a_ping_and_does_not_take_it_for_a_sign_of_the_leader() {
    let mut g = gate();
    g.on_message(&ack(LEAD, ME));
    assert!(g.take_heard());
    let ping = Envelope::Ping { from: OTHER.into() }.encode(TAG);
    assert_eq!(g.on_message(&ping), NONE);
    assert!(!g.take_heard(), "another follower's ping is not the leader");
    // Even one that names the leader's id as its sender (a follower cannot pose as the leader this way).
    let posing = Envelope::Ping { from: LEAD.into() }.encode(TAG);
    assert_eq!(g.on_message(&posing), NONE);
    assert!(!g.take_heard());
}

// ---- S5: the replay's frame sizes are exact ----

/// An open event record with a camera id of `pad` characters, spelled as the replay spells it (an open event has no `ended_at`
/// and no `end_reason` key), so a frame of the server and the replay's frame of the same event are the same size.
fn padded_event(id: u64, pad: usize) -> Value {
    let mut v = record(id, None);
    if let Some(o) = v.as_object_mut() {
        o.insert("camera".to_owned(), json!("c".repeat(pad)));
        o.remove("ended_at");
        o.remove("end_reason");
    }
    v
}

/// The replay frames (after the hello) of a leader whose open set is `events`, at `seq`.
fn replay_frames(seq: u64, events: &[Value]) -> Vec<String> {
    let mut r = relay();
    r.on_frame(HELLO);
    r.on_frame(
        &json!({ "v": 1, "type": "snapshot", "seq": seq, "events": events, "more": false })
            .to_string(),
    );
    texts_to(&r.on_join(ME), ME).into_iter().skip(1).collect()
}

/// An event whose snapshot frame (one event, `more: false`) is exactly `len` bytes at `seq`.
fn event_for_frame(id: u64, seq: u64, len: usize) -> Value {
    let frame_of = |e: &Value| {
        json!({ "v": 1, "type": "snapshot", "seq": seq, "events": [e], "more": false })
            .to_string()
            .len()
    };
    let bare = frame_of(&padded_event(id, 0));
    let e = padded_event(id, len - bare);
    assert_eq!(frame_of(&e), len);
    e
}

/// A live `opened` frame of exactly `len` bytes at `seq`.
fn opened_frame(seq: u64, id: u64, len: usize) -> String {
    let frame_of = |pad: usize| {
        json!({ "v": 1, "type": "event", "seq": seq, "change": "opened", "event": padded_event(id, pad) }).to_string()
    };
    let frame = frame_of(len - frame_of(0).len());
    assert_eq!(frame.len(), len);
    frame
}

/// S5: an event is left out of the replay only when its own snapshot frame is over the limit, and not before: the server's
/// snapshot part and the live frame at -1, exact and +1, for seqs of one to twenty digits. A snapshot frame is one byte longer
/// than the live frame of the same event and seq, so the live frame of `MAX_TEXT` bytes is the first that cannot be replayed.
#[test]
fn the_replay_keeps_an_event_whose_frame_fits_exactly_and_drops_one_byte_more() {
    for seq in [2u64, 7, 12_345, u64::MAX] {
        // The server's own snapshot part of exactly the limit is replayed whole.
        let fits = event_for_frame(5, seq, MAX_TEXT);
        let frames = replay_frames(seq, &[fits]);
        assert_eq!(frames.len(), 1, "seq {seq}");
        assert_eq!(frames[0].len(), MAX_TEXT, "seq {seq}");
        assert!(frames[0].contains(r#""id":5"#), "seq {seq}");
        // A live frame one byte under the limit: its replay frame is exactly the limit, and it is there.
        let mut r = relay();
        r.on_frame(HELLO);
        r.on_frame(&snapshot(1, &[], false));
        assert!(r.on_frame(&opened_frame(seq, 5, MAX_TEXT - 1)).is_some());
        let frames = texts_to(&r.on_join(ME), ME);
        assert_eq!(frames.len(), 2, "hello and one part, seq {seq}");
        assert_eq!(frames[1].len(), MAX_TEXT, "seq {seq}");
        assert!(frames[1].contains(r#""id":5"#), "seq {seq}");
        // A live frame of exactly the limit: the page holds it, its replay frame would be one byte over, so it is left out
        // (an empty part is replayed in its place).
        let mut r = relay();
        r.on_frame(HELLO);
        r.on_frame(&snapshot(1, &[], false));
        assert!(r.on_frame(&opened_frame(seq, 5, MAX_TEXT)).is_some());
        let frames = texts_to(&r.on_join(ME), ME);
        assert_eq!(frames.len(), 2, "seq {seq}");
        assert!(frames[1].contains(r#""events":[]"#), "seq {seq}");
    }
}

/// S5: a part is closed exactly at `REPLAY_PART_BYTES`: two events whose frame is exactly that size share a part, one byte
/// more and they do not; no part is over the size unless it holds one event.
#[test]
fn the_replay_splits_parts_exactly_at_the_part_size() {
    let seq = 9;
    let one = |pad| padded_event(1, pad);
    let two = |pad| padded_event(2, pad);
    let size_of = |pad_a: usize, pad_b: usize| {
        replay_frames(seq, &[one(pad_a), two(pad_b)])
            .iter()
            .map(String::len)
            .collect::<Vec<_>>()
    };
    // Find the camera padding at which the pair's single frame is exactly REPLAY_PART_BYTES.
    let base = size_of(0, 0)[0];
    let pad = (REPLAY_PART_BYTES - base) / 2;
    let exact = size_of(pad, pad + (REPLAY_PART_BYTES - base) % 2);
    assert_eq!(
        exact,
        vec![REPLAY_PART_BYTES],
        "both in one part, exactly full"
    );
    let over = size_of(pad, pad + (REPLAY_PART_BYTES - base) % 2 + 1);
    assert_eq!(over.len(), 2, "one byte more: two parts");
    assert!(over.iter().all(|n| *n <= REPLAY_PART_BYTES));
}

/// S5, memory and correctness: parts that bring no events are not stored and do not count, so a part with events after many
/// empty ones is kept (the unshared page's open set), and the number kept stays bounded.
#[test]
fn empty_parts_are_not_stored_and_a_later_part_with_events_is() {
    let mut r = relay();
    r.on_frame(HELLO);
    for _ in 0..(2 * MAX_SNAPSHOT_EVENTS) {
        r.on_frame(&snapshot(4, &[], true));
    }
    assert_eq!(
        texts_to(&r.on_join(ME), ME).len(),
        1,
        "only the hello is replayed for empty parts"
    );
    r.on_frame(&snapshot(4, &[1, 2, 3], true));
    assert_eq!(texts_to(&r.on_join(ME), ME).len(), 2);
    // A part that arrives with the cap reached adds nothing to replay and is not stored either.
    for part in 0..(MAX_SNAPSHOT_EVENTS / 10) {
        let first = 100 + 10 * u64::try_from(part).unwrap_or(0);
        let ids: Vec<u64> = (first..first + 10).collect();
        r.on_frame(&snapshot(4, &ids, true));
    }
    let kept = texts_to(&r.on_join(ME), ME).len();
    assert!(kept > 2, "parts with events are kept up to the cap");
    r.on_frame(&snapshot(4, &[9_999], true));
    assert_eq!(
        texts_to(&r.on_join(ME), ME).len(),
        kept,
        "the cap is reached"
    );
}
