//! Adversary round 2 for #626 (PR #688 at ee6bf44): the pure part of the shared event socket (`event_share`), public API only.
//! Synthetic values; no network, no clock.
//!
//! The oracle of every S5 row is an unshared page: a `Session` fed the whole server stream. A follower that joins at some
//! point (its page fed the leader's replay, then every later live frame) must end with the same open set and `seq`.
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
    Act, Election, Envelope, Gate, LEADER_SILENCE_MS, Mode, Out, PING_DEADLINE_MS, Parking, Relay,
};
use wardenlens_ui::event_stream::{MAX_SNAPSHOT_EVENTS, MAX_TEXT, Session, Step};

const TAG: &str = "00112233445566ff";
const LEAD: &str = "aaaaaaaaaaaaaaaa";
const ME: &str = "bbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccc";
const HELLO: &str = r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}"#;

fn record_cam(id: u64, camera: &str, end: Option<i64>) -> Value {
    json!({
        "id": id, "camera": camera, "kind": "person", "sources": ["onvif"],
        "started_at": 1_000 + i64::try_from(id).unwrap_or(0), "ended_at": end,
        "end_reason": end.map(|_| "stopped"), "truncated": false
    })
}

fn record(id: u64, end: Option<i64>) -> Value {
    record_cam(id, "cam-1", end)
}

fn snapshot(seq: u64, ids: &[u64], more: bool) -> String {
    let events: Vec<Value> = ids.iter().map(|id| record(*id, None)).collect();
    json!({ "v": 1, "type": "snapshot", "seq": seq, "events": events, "more": more }).to_string()
}

fn event_cam(seq: u64, change: &str, id: u64, camera: &str, end: Option<i64>) -> String {
    json!({ "v": 1, "type": "event", "seq": seq, "change": change, "event": record_cam(id, camera, end) })
        .to_string()
}

fn event(seq: u64, change: &str, id: u64, end: Option<i64>) -> String {
    event_cam(seq, change, id, "cam-1", end)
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

/// What an unshared page holds after the whole stream.
fn direct(stream: &[String]) -> BTreeMap<u64, EventDto> {
    let mut s = Session::new();
    let mut set = BTreeMap::new();
    for f in stream {
        apply(&mut set, &s.on_text(f));
    }
    set
}

/// What a follower's page holds when it joins after `at` frames of the stream (its channel opened at the join, so the leader's
/// earlier broadcasts never reach it), counting the `hello`s its page saw.
fn joined(stream: &[String], at: usize) -> (BTreeMap<u64, EventDto>, usize, bool) {
    let mut leader = Relay::new(LEAD, TAG);
    for f in &stream[..at] {
        leader.on_frame(f);
    }
    let mut g = Gate::new(TAG, ME);
    let mut s = Session::new();
    let mut set = BTreeMap::new();
    let mut hellos = 0;
    let mut feed = |raw: &str, g: &mut Gate| {
        for out in g.on_message(raw) {
            if let Out::Text(t) = out {
                hellos += usize::from(t == HELLO);
                apply(&mut set, &s.on_text(&t));
            }
        }
    };
    for raw in leader.on_join(ME) {
        feed(&raw, &mut g);
    }
    for f in &stream[at..] {
        if let Some(raw) = leader.on_frame(f) {
            feed(&raw, &mut g);
        }
    }
    let acked = g.acked();
    (set, hellos, acked)
}

/// A live `opened` frame with `seq` whose length is exactly `len` bytes (padding the camera id).
fn opened_of_len(seq: u64, id: u64, len: usize) -> String {
    let base = event_cam(seq, "opened", id, "", None);
    let pad = len
        .checked_sub(base.len())
        .expect("len above the bare frame");
    let frame = event_cam(seq, "opened", id, &"c".repeat(pad), None);
    assert_eq!(frame.len(), len);
    frame
}

// ---- S5: the replay of a synced leader against an unshared page ----

/// S5: a page accepts every frame up to `MAX_TEXT` bytes, so an open event whose live `opened` frame is within the limit is
/// in an unshared page's open set. A follower that joins later must get it in the replay whenever a `snapshot` frame can
/// hold it at all (the snapshot envelope with the same `seq` is one byte longer than the event envelope, so only a frame of
/// exactly `MAX_TEXT` bytes cannot be replayed). The replay skips an event whose own JSON is over `MAX_TEXT - 96`, so every
/// event between those sizes is open on the leader's page and missing on every joiner's.
#[test]
fn a_joiner_gets_an_open_event_whose_live_frame_was_within_the_limit() {
    let mut missing = Vec::new();
    for len in (MAX_TEXT - 200)..MAX_TEXT {
        let stream = vec![
            HELLO.to_owned(),
            snapshot(1, &[], false),
            opened_of_len(2, 42, len),
        ];
        let want = direct(&stream);
        assert!(
            want.contains_key(&42),
            "len {len}: the unshared page holds it"
        );
        // The snapshot frame that would carry it (seq 2, the model's) fits the limit.
        let mut s = Session::new();
        s.on_text(HELLO);
        s.on_text(&stream[1]);
        let Step::Event(e) = s.on_text(&stream[2]) else {
            panic!("len {len}: not an event")
        };
        let fit = json!({ "v": 1, "type": "snapshot", "seq": 2, "events": [e], "more": false })
            .to_string();
        if fit.len() > MAX_TEXT {
            continue;
        }
        let (got, hellos, acked) = joined(&stream, stream.len());
        assert!(acked);
        assert_eq!(hellos, 1);
        if !got.contains_key(&42) {
            missing.push(len);
        }
    }
    assert!(
        missing.is_empty(),
        "{} live `opened` frame sizes from {} to {} bytes (limit {MAX_TEXT}) whose event fits a replay snapshot frame: the leader's page shows the event, a tab that joins later never does",
        missing.len(),
        missing.first().copied().unwrap_or(0),
        missing.last().copied().unwrap_or(0)
    );
}

/// The same for an event that came in the server's own snapshot (its part frame, `more: false`, within the limit).
#[test]
fn a_joiner_gets_an_open_event_that_came_in_a_snapshot_part_within_the_limit() {
    let base = json!({ "v": 1, "type": "snapshot", "seq": 3, "events": [record_cam(9, "", None)], "more": false })
        .to_string();
    let pad = MAX_TEXT - base.len();
    let part = json!({ "v": 1, "type": "snapshot", "seq": 3, "events": [record_cam(9, &"c".repeat(pad), None)], "more": false })
        .to_string();
    assert_eq!(part.len(), MAX_TEXT);
    let stream = vec![HELLO.to_owned(), part];
    let want = direct(&stream);
    assert!(want.contains_key(&9));
    let (got, _, _) = joined(&stream, stream.len());
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>(),
        "a server snapshot part of exactly {MAX_TEXT} bytes: the leader's page holds event 9, a joiner's replay leaves it out"
    );
}

/// S5 with the parts cap: a snapshot that is still arriving is replayed as the raw parts so far. Parts with no events count
/// against `MAX_STORED_PARTS` while they bring no events, so after that many empty parts a part that does carry events is no
/// longer kept, although the page (and the leader's own page) still takes its events (`Session` caps events, not parts).
#[test]
fn a_joiner_mid_snapshot_after_many_empty_parts_gets_the_later_events() {
    let mut stream = vec![HELLO.to_owned()];
    for _ in 0..MAX_SNAPSHOT_EVENTS {
        stream.push(snapshot(4, &[], true));
    }
    stream.push(snapshot(4, &[1, 2, 3], true));
    let at = stream.len();
    stream.push(snapshot(4, &[], false));
    let want = direct(&stream);
    assert_eq!(want.len(), 3);
    let (got, hellos, _) = joined(&stream, at);
    assert_eq!(hellos, 1);
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>(),
        "after {MAX_SNAPSHOT_EVENTS} empty parts the part with events 1 to 3 was not kept for the replay"
    );
}

/// The cap itself must still hold for a mix: never more than the cap of parts kept, whatever the mix of empty and full parts.
#[test]
fn the_parts_kept_stay_bounded_for_a_mix_of_empty_and_full_parts() {
    let mut r = Relay::new(LEAD, TAG);
    r.on_frame(HELLO);
    let mut id = 1u64;
    for i in 0..(10 * MAX_SNAPSHOT_EVENTS) {
        if i % 3 == 0 {
            r.on_frame(&snapshot(4, &[id], true));
            id += 1;
        } else {
            r.on_frame(&snapshot(4, &[], true));
        }
    }
    let replay = r.on_join(ME);
    // ack + hello + parts
    assert!(
        replay.len() <= MAX_SNAPSHOT_EVENTS + 2,
        "{} messages in one replay",
        replay.len()
    );
}

// ---- S5/S6 over arbitrary interleavings, two followers ----

fn arb_stream() -> impl Strategy<Value = Vec<String>> {
    let ids = proptest::collection::vec(1u64..30, 0..8);
    let ops = proptest::collection::vec((0u8..7, 1u64..30), 0..30);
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
        for (op, id) in ops {
            seq += 1;
            match op {
                0 | 1 => out.push(event(seq, "opened", id, None)),
                2 => out.push(event(seq, "updated", id, None)),
                3 => out.push(event(seq, "closed", id, Some(5_000))),
                4 => {
                    // A resync with a snapshot of two parts.
                    out.push(r#"{"v":1,"type":"resync","reason":"lagged"}"#.to_owned());
                    out.push(snapshot(seq, &[id], true));
                    out.push(snapshot(seq, &[id + 1], false));
                }
                5 => out.push(event(seq, "opened", id, None).replace("\"v\":1", "\"v\":2")),
                _ => out.push(r#"{"v":1,"type":"storage_alert","x":1}"#.to_owned()),
            }
        }
        out
    })
}

/// One follower of the two-follower model.
struct F {
    g: Gate,
    s: Session,
    set: BTreeMap<u64, EventDto>,
    hellos: usize,
    open_at: usize,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Two followers that join at different points, each with its channel open from some earlier point (so each sees the
    /// leader's broadcasts and the other's replay before its own ack), both end where an unshared page ends, each page sees
    /// exactly one hello, and every frame the leader broadcasts after a follower's ack reaches it once.
    #[test]
    fn two_followers_joining_anywhere_agree_with_an_unshared_page(
        stream in arb_stream(),
        a in 0usize..60,
        b in 0usize..60,
        back_a in 0usize..5,
        back_b in 0usize..5,
    ) {
        let n = stream.len();
        let (a, b) = (a.min(n), b.min(n));
        let (open_a, open_b) = (a.saturating_sub(back_a), b.saturating_sub(back_b));
        let want = direct(&stream);
        let mut leader = Relay::new(LEAD, TAG);
        let mut fs = [
            F { g: Gate::new(TAG, ME), s: Session::new(), set: BTreeMap::new(), hellos: 0, open_at: open_a },
            F { g: Gate::new(TAG, OTHER), s: Session::new(), set: BTreeMap::new(), hellos: 0, open_at: open_b },
        ];
        let joins = [(a, ME), (b, OTHER)];
        let deliver = |fs: &mut [F; 2], i: usize, raw: &str| {
            for (k, f) in fs.iter_mut().enumerate() {
                if k == i || i == usize::MAX {
                    for out in f.g.on_message(raw) {
                        if let Out::Text(t) = out {
                            f.hellos += usize::from(t == HELLO);
                            apply(&mut f.set, &f.s.on_text(&t));
                        }
                    }
                }
            }
        };
        for pos in 0..=n {
            // Joins read by the leader at this position (in order a then b).
            for (at, who) in joins {
                if at == pos {
                    for raw in leader.on_join(who) {
                        for k in 0..2 {
                            if fs[k].open_at <= pos { deliver(&mut fs, k, &raw); }
                        }
                    }
                }
            }
            let Some(frame) = stream.get(pos) else { break };
            if let Some(raw) = leader.on_frame(frame) {
                for k in 0..2 {
                    if fs[k].open_at <= pos { deliver(&mut fs, k, &raw); }
                }
            }
        }
        for (k, f) in fs.iter().enumerate() {
            prop_assert!(f.g.acked(), "follower {k}");
            prop_assert!(f.hellos <= 1, "follower {k}: {} hellos", f.hellos);
            prop_assert_eq!(&f.set, &want, "follower {} joined at {:?}", k, joins[k].0);
        }
    }
}

// ---- S6: binding ----

/// S6: once bound, a later `ack` of another leader addressed to this follower (a second election in a split group, or a stale
/// one) must not move the binding, and its frames stay ignored.
#[test]
fn a_bound_follower_ignores_a_second_ack_and_its_frames() {
    let mut leader = Relay::new(LEAD, TAG);
    leader.on_frame(HELLO);
    leader.on_frame(&snapshot(1, &[5], false));
    let mut g = Gate::new(TAG, ME);
    let mut texts = Vec::new();
    for raw in leader.on_join(ME) {
        for out in g.on_message(&raw) {
            if let Out::Text(t) = out {
                texts.push(t);
            }
        }
    }
    assert_eq!(texts.len(), 2);
    let mut rogue = Relay::new(OTHER, TAG);
    rogue.on_frame(HELLO);
    rogue.on_frame(&snapshot(1, &[6], false));
    for raw in rogue.on_join(ME) {
        assert_eq!(g.on_message(&raw), Vec::<Out>::new());
    }
    assert_eq!(
        g.on_message(&rogue.on_close(1011)),
        Vec::<Out>::new(),
        "another leader's close"
    );
    assert_eq!(g.on_message(&leader.on_close(1000)), vec![Out::Close(1000)]);
}

/// S6/S7: a close of the bound leader that comes before its `hello` (its socket was refused) is still the follower's close.
#[test]
fn a_close_of_the_bound_leader_before_any_hello_is_handed_over() {
    let leader = Relay::new(LEAD, TAG);
    let mut g = Gate::new(TAG, ME);
    for raw in leader.on_join(ME) {
        assert_eq!(g.on_message(&raw), Vec::<Out>::new());
    }
    assert!(g.acked());
    assert_eq!(g.on_message(&leader.on_close(1006)), vec![Out::Close(1006)]);
    assert_eq!(g.on_lock_released(), None, "one close per connection");
    assert_eq!(g.on_silence(), None);
}

// ---- S13: silence over time ----

/// S13 over a long run: a live leader that beats every 5 s (with its timer up to 1 s late, the hidden-tab clamp) never makes
/// an acked follower silent, whatever the follower's own tick jitter.
#[test]
fn a_leader_beating_with_a_late_timer_never_trips_the_silence_over_an_hour() {
    let mut e = Election::start(true, true).0;
    assert_eq!(e.on_lock_answer(false), Act::Join);
    e.on_ack();
    e.on_heard(0);
    let mut beat_at = 0u64;
    let mut tick_at = 0u64;
    let mut k = 0u64;
    while beat_at < 3_600_000 {
        // Beat 5 s plus up to 1 s late; the follower ticks every 5 s plus up to 1 s late, interleaved by time.
        let next_beat = beat_at + 5_000 + (k * 7_919) % 1_000;
        while tick_at + 5_000 < next_beat {
            tick_at += 5_000 + (k * 104_729) % 1_000;
            assert_eq!(
                e.on_tick(tick_at),
                Act::None,
                "tick at {tick_at}, last beat {beat_at}"
            );
        }
        beat_at = next_beat;
        e.on_heard(beat_at);
        k += 1;
    }
    assert_eq!(e.mode(), Mode::Following);
}

/// S13: the silence is measured from the last message, so a follower that ticks exactly at the silence probes (a `ping`) and
/// one tick earlier does not; the ping's deadline then ends it, exactly at the deadline; after it trips nothing else happens.
#[test]
fn the_silence_trips_at_exactly_the_limit_and_once() {
    let mut e = Election::start(true, true).0;
    e.on_lock_answer(false);
    e.on_ack();
    e.on_heard(1_000);
    assert_eq!(e.on_tick(1_000 + LEADER_SILENCE_MS - 1), Act::None);
    assert_eq!(e.on_tick(1_000 + LEADER_SILENCE_MS), Act::Probe);
    let ping = 1_000 + LEADER_SILENCE_MS;
    let deadline = u64::try_from(PING_DEADLINE_MS).expect("a positive deadline");
    assert_eq!(e.on_tick(ping + deadline - 1), Act::None);
    assert_eq!(e.on_tick(ping + deadline), Act::Silent);
    assert_eq!(e.mode(), Mode::Ended);
    assert_eq!(e.on_tick(u64::MAX), Act::None);
    assert_eq!(e.on_queued_grant(), Act::None);
    assert_eq!(e.on_leader_close(), Act::None);
    assert_eq!(e.on_join_timeout(), Act::None);
    assert_eq!(e.on_drop(), Act::None);
}

/// S13: a clock that goes backwards (a heard time after the tick's) never trips the silence.
#[test]
fn a_heard_time_after_the_tick_does_not_trip_the_silence() {
    let mut e = Election::start(true, true).0;
    e.on_lock_answer(false);
    e.on_ack();
    e.on_heard(50_000);
    assert_eq!(e.on_tick(10_000), Act::None);
}

/// S13 race: a freeze of a leader whose socket has already closed does nothing more (one release).
#[test]
fn a_freeze_after_the_socket_closed_releases_nothing_twice() {
    let mut e = Election::start(true, true).0;
    assert_eq!(e.on_lock_answer(true), Act::StartSocket);
    assert_eq!(e.on_socket_closed(), Act::ReleaseLock);
    assert_eq!(e.on_freeze(), Act::None);
    assert_eq!(e.on_drop(), Act::None);
    let mut e = Election::start(true, true).0;
    e.on_lock_answer(true);
    assert_eq!(e.on_freeze(), Act::ReleaseLock);
    assert_eq!(e.on_socket_closed(), Act::None);
    assert_eq!(e.on_freeze(), Act::None);
    assert_eq!(e.on_drop(), Act::None);
}

// ---- S14: parking ----

/// S14: a hold parked for one group is never adopted by another, and each group's hold is let go by its own expiry only;
/// interleaved parks of two groups, adoptions and expiries in any order keep each group to its own value.
#[test]
fn parked_holds_of_two_groups_never_cross_and_each_expires_once() {
    let mut p: Parking<&str> = Parking::new();
    let (ida, _) = p.park("wardenlens.events.a", "A1");
    let (idb, _) = p.park("wardenlens.events.b", "B1");
    assert_eq!(p.adopt("wardenlens.events.c"), None);
    assert_eq!(p.adopt("wardenlens.events.b"), Some("B1"));
    assert_eq!(p.expire(idb), None, "adopted: its timer lets nothing go");
    let (ida2, older) = p.park("wardenlens.events.a", "A2");
    assert_eq!(
        older,
        Some("A1"),
        "the older hold of the group is handed back to be let go"
    );
    assert_eq!(
        p.expire(ida),
        None,
        "the replaced hold's timer lets nothing go"
    );
    assert_eq!(p.expire(ida2), Some("A2"));
    assert!(p.is_empty());
    // A prefix of a group name is another group.
    p.park("wardenlens.events.ab", "AB");
    assert_eq!(p.adopt("wardenlens.events.a"), None);
    assert_eq!(p.len(), 1);
}

/// S3: a `beat` cannot be smuggled through another kind's fields: a `frame` without `text`, a `beat` with `to`, and the
/// round trip of every envelope of the group.
#[test]
fn a_beat_round_trips_and_extra_fields_do_not_change_its_kind() {
    let raw = Envelope::Beat {
        lead: LEAD.to_owned(),
    }
    .encode(TAG);
    assert_eq!(
        Envelope::decode(&raw, TAG),
        Some(Envelope::Beat {
            lead: LEAD.to_owned()
        })
    );
    let with_to =
        json!({ "v": 1, "k": "beat", "s": TAG, "lead": LEAD, "to": ME, "text": HELLO }).to_string();
    assert_eq!(
        Envelope::decode(&with_to, TAG),
        Some(Envelope::Beat {
            lead: LEAD.to_owned()
        })
    );
    let frame_no_text = json!({ "v": 1, "k": "frame", "s": TAG, "lead": LEAD }).to_string();
    assert_eq!(Envelope::decode(&frame_no_text, TAG), None);
    assert_eq!(Envelope::decode(&raw, "00112233445566fe"), None);
}
