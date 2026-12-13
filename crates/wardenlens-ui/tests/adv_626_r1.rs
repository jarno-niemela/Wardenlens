//! Adversary round 1 for #626 (PR #688 at e3599d7): the pure part of the shared event socket (`event_share`), public API only.
//! Synthetic values; no network, no clock.
//!
//! The follower's channel is open **before** its `join` is read by the leader (`shared_socket::start_follower` opens the
//! channel, then posts `join`), so a follower can receive the leader's live broadcast frames that the leader sent between the
//! two. The PR's own proptest feeds the follower nothing before the replay; these tests feed it that window too.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use serde_json::{Value, json};
use wardenlens_ui::api::types::EventDto;
use wardenlens_ui::event_share::{
    Act, Election, Envelope, Gate, MAX_ENVELOPE, Mode, Out, Relay, session_tag,
};
use wardenlens_ui::event_stream::{Session, Step};

const TAG: &str = "00112233445566ff";
const LEAD: &str = "aaaaaaaaaaaaaaaa";
const ME: &str = "bbbbbbbbbbbbbbbb";
const HELLO: &str = r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}"#;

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

fn apply(set: &mut BTreeMap<u64, EventDto>, step: &Step) {
    match step {
        Step::Nothing => {}
        Step::Snapshot { open, .. } => {
            set.clear();
            for e in open {
                set.insert(e.id, e.clone());
            }
        }
        Step::Event(e) => {
            if e.ended_at.is_none() {
                set.insert(e.id, e.clone());
            } else {
                set.remove(&e.id);
            }
        }
    }
}

/// S4/S6: the leader's socket delivers `hello` while a follower's `join` is in flight. The follower's channel is already open,
/// so it gets the broadcast `hello` first, then the leader's `ack` (addressed to it) and the replay. The `ack` must count:
/// otherwise the join timer (S4) fires and the follower opens a socket of its own although it is being served.
#[test]
fn an_ack_after_a_broadcast_hello_still_counts() {
    let mut leader = Relay::new(LEAD, TAG);
    let mut g = Gate::new(TAG, ME);
    // The leader's socket: hello. Broadcast; the follower's channel is open.
    let live = leader.on_frame(HELLO).expect("relayed");
    // Changed in round 2 (the binding design forces it): a follower binds only on an ack addressed to it, so the broadcast
    // `hello` before the ack is dropped (the replay after the ack carries it, so the page sees it once).
    let out = g.on_message(&live);
    assert_eq!(out, Vec::<Out>::new());
    assert!(!g.acked());
    // Now the leader reads the join: ack plus replay, all addressed to the follower.
    let mut texts = Vec::new();
    for raw in leader.on_join(ME) {
        for out in g.on_message(&raw) {
            if let Out::Text(t) = out {
                texts.push(t);
            }
        }
    }
    assert!(
        g.acked(),
        "the leader acked this follower, but the gate does not count the ack: the join timer will open a second socket (S4)"
    );
    assert_eq!(
        texts,
        vec![HELLO.to_owned()],
        "the page sees the hello once"
    );
}

/// The same race seen through the election, as `shared_socket::on_follower_channel` drives it: `on_ack` only when the gate
/// says `acked()`, so the join timeout then falls back to a socket of its own (S11) though the leader answered.
#[test]
fn a_served_follower_does_not_fall_back_after_the_join_timeout() {
    let (mut e, act) = Election::start(true, true);
    assert_eq!(act, Act::None);
    assert_eq!(e.on_lock_answer(false), Act::Join);
    let mut leader = Relay::new(LEAD, TAG);
    let mut g = Gate::new(TAG, ME);
    let mut raws = vec![leader.on_frame(HELLO).expect("relayed")];
    raws.extend(leader.on_join(ME));
    raws.push(
        leader
            .on_frame(&snapshot(3, &[1, 2], false))
            .expect("relayed"),
    );
    for raw in raws {
        g.on_message(&raw);
        if g.acked() {
            e.on_ack();
        }
    }
    assert_eq!(
        e.on_join_timeout(),
        Act::None,
        "the follower was acked and streamed, yet the timeout opens its own socket"
    );
    assert_eq!(e.mode(), Mode::Following);
}

/// The same race over whole streams: the follower's channel opens after `open_at` frames, its join is read after `join_at`.
/// It must end with the open set of an unshared page, be acked, and see exactly one `hello` (one start, S5: "the same
/// sequence an unshared page gets from the server").
fn stream_strategy() -> impl Strategy<Value = Vec<String>> {
    let ids = proptest::collection::vec(1u64..20, 0..5);
    let ops = proptest::collection::vec((0u8..4, 1u64..20), 0..12);
    (ids, ops).prop_map(|(open, ops)| {
        let mut out = vec![HELLO.to_owned(), snapshot(10, &open, false)];
        let mut seq = 10u64;
        for (op, id) in ops {
            seq += 1;
            out.push(match op {
                0 | 1 => event(seq, "opened", id, None),
                2 => event(seq, "updated", id, None),
                _ => event(seq, "closed", id, Some(5_000)),
            });
        }
        out
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn a_follower_whose_channel_opened_before_its_join_was_read_agrees_and_is_acked(
        stream in stream_strategy(),
        open_at in 0usize..16,
        gap in 0usize..4,
    ) {
        let open_at = open_at.min(stream.len());
        let join_at = (open_at + gap).min(stream.len());
        let mut direct = Session::new();
        let mut want = BTreeMap::new();
        for f in &stream {
            apply(&mut want, &direct.on_text(f));
        }
        let mut leader = Relay::new(LEAD, TAG);
        let mut g = Gate::new(TAG, ME);
        let mut follower = Session::new();
        let mut got = BTreeMap::new();
        let mut hellos = 0usize;
        let mut feed = |raw: &str, g: &mut Gate, follower: &mut Session, got: &mut BTreeMap<u64, EventDto>| {
            for out in g.on_message(raw) {
                if let Out::Text(t) = out {
                    if t == HELLO {
                        hellos += 1;
                    }
                    apply(got, &follower.on_text(&t));
                }
            }
        };
        for f in &stream[..open_at] {
            leader.on_frame(f);
        }
        for f in &stream[open_at..join_at] {
            let raw = leader.on_frame(f).expect("relayed");
            feed(&raw, &mut g, &mut follower, &mut got);
        }
        for raw in leader.on_join(ME) {
            feed(&raw, &mut g, &mut follower, &mut got);
        }
        for f in &stream[join_at..] {
            let raw = leader.on_frame(f).expect("relayed");
            feed(&raw, &mut g, &mut follower, &mut got);
        }
        prop_assert_eq!(&got, &want);
        prop_assert!(g.acked(), "open_at {} join_at {}", open_at, join_at);
        prop_assert_eq!(hellos, 1, "the page saw {} hellos (open_at {}, join_at {})", hellos, open_at, join_at);
    }
}

/// S3: a deeply nested unknown field inside the size limit is ignored (unknown fields are), not a stack overflow.
#[test]
fn a_deeply_nested_unknown_field_is_ignored_without_overflowing() {
    let depth = (MAX_ENVELOPE - 200) / 2;
    let raw = format!(
        r#"{{"v":1,"k":"join","s":"{TAG}","from":"{ME}","x":{}{}}}"#,
        "[".repeat(depth),
        "]".repeat(depth)
    );
    assert!(raw.len() <= MAX_ENVELOPE);
    assert_eq!(
        Envelope::decode(&raw, TAG),
        Some(Envelope::Join {
            from: ME.to_owned()
        })
    );
}

/// S3: duplicate keys, a float code, a negative code, a `to` of the wrong kind, a non-string `text` are each dropped.
#[test]
fn ambiguous_and_mistyped_fields_are_dropped() {
    let rows = [
        format!(r#"{{"v":1,"k":"join","s":"{TAG}","from":"{ME}","from":"{LEAD}"}}"#),
        format!(r#"{{"v":1,"k":"close","s":"{TAG}","lead":"{LEAD}","code":1000.0}}"#),
        format!(r#"{{"v":1,"k":"close","s":"{TAG}","lead":"{LEAD}","code":-1}}"#),
        format!(r#"{{"v":1,"k":"close","s":"{TAG}","lead":"{LEAD}","code":66536}}"#),
        format!(r#"{{"v":1,"k":"frame","s":"{TAG}","lead":"{LEAD}","to":7,"text":"x"}}"#),
        format!(r#"{{"v":1,"k":"frame","s":"{TAG}","lead":"{LEAD}","text":7}}"#),
        format!(r#"{{"v":1.0,"k":"join","s":"{TAG}","from":"{ME}"}}"#),
        format!(r#"{{"v":1,"k":"JOIN","s":"{TAG}","from":"{ME}"}}"#),
        format!(
            r#"{{"v":1,"k":"join","s":"{}","from":"{ME}"}}"#,
            TAG.to_uppercase()
        ),
        format!(
            r#"{{"v":1,"k":"join","s":"{TAG}","from":"{}"}}"#,
            ME.to_uppercase()
        ),
        format!("\u{feff}{{\"v\":1,\"k\":\"join\",\"s\":\"{TAG}\",\"from\":\"{ME}\"}}"),
    ];
    for raw in rows {
        assert_eq!(Envelope::decode(&raw, TAG), None, "{raw}");
    }
}

/// The group tag never contains the token, and a token that differs in one byte (a CSRF rotation) is another group.
#[test]
fn a_rotated_token_is_another_group_and_the_tag_hides_the_token() {
    let a = "AbCdEf0123456789-token";
    let b = "AbCdEf0123456789-tokeo";
    assert_ne!(session_tag(a), session_tag(b));
    assert!(!session_tag(a).contains("token"));
    // A long token, unicode and NUL bytes still give 16 lower hex.
    for t in ["", "\0", "\u{202e}rtl", &"x".repeat(100_000)] {
        let tag = session_tag(t);
        assert_eq!(tag.len(), 16);
        assert!(
            tag.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }
}

/// S5: the replay of a synced leader is a snapshot a fresh page accepts with the leader's seq, and a live event at that seq
/// (already in the model) is not applied twice by the follower.
#[test]
fn a_live_event_at_the_replayed_seq_is_not_applied_twice() {
    let mut leader = Relay::new(LEAD, TAG);
    leader.on_frame(HELLO);
    leader.on_frame(&snapshot(5, &[1], false));
    leader.on_frame(&event(6, "opened", 2, None));
    let mut g = Gate::new(TAG, ME);
    let mut s = Session::new();
    let mut steps = Vec::new();
    for raw in leader.on_join(ME) {
        for out in g.on_message(&raw) {
            if let Out::Text(t) = out {
                steps.push(s.on_text(&t));
            }
        }
    }
    let dup = leader
        .on_frame(&event(6, "opened", 2, None))
        .expect("relayed");
    for out in g.on_message(&dup) {
        if let Out::Text(t) = out {
            steps.push(s.on_text(&t));
        }
    }
    let events = steps.iter().filter(|s| matches!(s, Step::Event(_))).count();
    assert_eq!(events, 0, "{steps:?}");
}
