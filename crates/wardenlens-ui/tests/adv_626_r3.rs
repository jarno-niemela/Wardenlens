//! Adversary round 3 for #626 (PR #688 at c4505bb): the pure part of the shared event socket (`event_share`), public API only.
//! Synthetic values; no network, no clock (simulated milliseconds only).
//!
//! The oracle of every S5 row is an unshared page: a `Session` fed the whole server stream. A follower that joins at some
//! point (its page fed the leader's replay, then every later live frame) must end with the same open set.
//!
//! The S13 rows model the follower's silence loop of `shared_socket/follower.rs` (`watch_leader`): sleep `PING_DEADLINE_MS`
//! while a ping waits for its answer, else `BEAT_INTERVAL_MS`, then `Election::on_tick`; a leader's answer to a ping is a
//! message the follower's handler reads (`Gate::on_message`, then `Election::on_heard` when `take_heard`).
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
    Act, BEAT_INTERVAL_MS, Election, Envelope, Gate, LEADER_SILENCE_MS, Mode, Out,
    PING_DEADLINE_MS, REPLAY_PART_BYTES, Relay,
};
use wardenlens_ui::event_stream::{MAX_TEXT, Session, Step};

const TAG: &str = "00112233445566ff";
const LEAD: &str = "aaaaaaaaaaaaaaaa";
const ME: &str = "bbbbbbbbbbbbbbbb";
const HELLO: &str = r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}"#;

fn record_cam(id: u64, camera: &str, end: Option<i64>) -> Value {
    json!({
        "id": id, "camera": camera, "kind": "person", "sources": ["onvif"],
        "started_at": 1_000 + i64::try_from(id).unwrap_or(0), "ended_at": end,
        "end_reason": end.map(|_| "stopped"), "truncated": false
    })
}

fn snapshot(seq: u64, ids: &[u64], more: bool) -> String {
    let events: Vec<Value> = ids
        .iter()
        .map(|id| record_cam(*id, "cam-1", None))
        .collect();
    json!({ "v": 1, "type": "snapshot", "seq": seq, "events": events, "more": more }).to_string()
}

fn event_cam(seq: u64, change: &str, id: u64, camera: &str, end: Option<i64>) -> String {
    json!({ "v": 1, "type": "event", "seq": seq, "change": change, "event": record_cam(id, camera, end) })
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

/// What an unshared page holds after the whole stream.
fn direct(stream: &[String]) -> BTreeMap<u64, EventDto> {
    let mut s = Session::new();
    let mut set = BTreeMap::new();
    for f in stream {
        apply(&mut set, &s.on_text(f));
    }
    set
}

/// What a follower's page holds when it joins after `at` frames, and every replay frame the leader addressed to it.
fn joined(stream: &[String], at: usize) -> (BTreeMap<u64, EventDto>, Vec<String>) {
    let mut leader = Relay::new(LEAD, TAG);
    for f in &stream[..at] {
        leader.on_frame(f);
    }
    let mut g = Gate::new(TAG, ME);
    let mut s = Session::new();
    let mut set = BTreeMap::new();
    let mut replay = Vec::new();
    for raw in leader.on_join(ME) {
        if let Some(Envelope::Frame { text, .. }) = Envelope::decode(&raw, TAG) {
            replay.push(text);
        }
        for out in g.on_message(&raw) {
            if let Out::Text(t) = out {
                apply(&mut set, &s.on_text(&t));
            }
        }
    }
    for f in &stream[at..] {
        if let Some(raw) = leader.on_frame(f) {
            for out in g.on_message(&raw) {
                if let Out::Text(t) = out {
                    apply(&mut set, &s.on_text(&t));
                }
            }
        }
    }
    (set, replay)
}

/// A live `opened` frame with `seq` whose length is exactly `len` bytes (padding the camera id), spelled in the server's key
/// order (`v` first, then `type`, `seq`, `change`, `event`: `wardenlens-api` `events_ws::message::encode`).
fn opened_of_len(seq: u64, id: u64, len: usize) -> String {
    let frame = |camera: &str| {
        format!(
            r#"{{"v":1,"type":"event","seq":{seq},"change":"opened","event":{}}}"#,
            record_cam(id, camera, None)
        )
    };
    let pad = len
        .checked_sub(frame("").len())
        .expect("len above the bare frame");
    let out = frame(&"c".repeat(pad));
    assert_eq!(out.len(), len);
    out
}

// ---- S5: the exact replay margin ----

/// S5 with the exact margin: the replay's `snapshot` frame is measured with the model's `seq`, which may have more digits than
/// the `seq` of the event's own live frame (opened at 9, the model at 10). An event whose live frame (in the server's key order)
/// was one to four bytes under `MAX_TEXT` must still reach a later joiner.
#[test]
fn a_joiner_gets_an_event_whose_live_frame_fit_after_the_seq_gained_a_digit() {
    let mut missing = Vec::new();
    for (opened_seq, next_seq) in [(9u64, 10u64), (99, 100), (999, 1_000)] {
        for len in (MAX_TEXT - 4)..MAX_TEXT {
            let stream = vec![
                HELLO.to_owned(),
                snapshot(1, &[], false),
                opened_of_len(opened_seq, 42, len),
                event_cam(next_seq, "opened", 7, "cam-1", None),
            ];
            let want = direct(&stream);
            assert!(want.contains_key(&42), "the unshared page holds 42");
            let (got, _) = joined(&stream, stream.len());
            if !got.contains_key(&42) {
                missing.push((opened_seq, len));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "(seq, live frame length) of events the leader's page shows and a later joiner never does, although each live frame was \
         under MAX_TEXT ({MAX_TEXT}): {missing:?}"
    );
}

prop_compose! {
    /// A stream of opens and closes of events whose sizes reach across the 4 KiB part bound (but stay well under the 8 KiB
    /// frame limit with the digits the stream's `seq`s can have).
    fn arb_sized_stream()(
        sizes in proptest::collection::vec(0usize..4_200, 1..12),
        closes in proptest::collection::vec(any::<prop::sample::Index>(), 0..6),
        snap_open in 0usize..4,
    ) -> Vec<String> {
        let mut out = vec![HELLO.to_owned()];
        let first: Vec<u64> = (1..=u64::try_from(snap_open).unwrap_or(0)).collect();
        out.push(snapshot(100, &first, false));
        let mut seq = 100u64;
        let mut ids = first.clone();
        for (i, size) in sizes.iter().enumerate() {
            seq += 1;
            let id = 100 + u64::try_from(i).unwrap_or(0);
            out.push(event_cam(seq, "opened", id, &"c".repeat(*size), None));
            ids.push(id);
        }
        for c in closes {
            if ids.is_empty() { break; }
            let id = ids.remove(c.index(ids.len()));
            seq += 1;
            out.push(event_cam(seq, "closed", id, "cam-1", Some(5_000)));
        }
        out
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// S5 with events of any size up to past one part: a joiner at every point ends where an unshared page ends, every replay
    /// frame is within the page's limit, and a replay part that carries more than one event is within `REPLAY_PART_BYTES`.
    #[test]
    fn a_joiner_with_events_around_the_part_bound_agrees_with_an_unshared_page(stream in arb_sized_stream()) {
        let want = direct(&stream);
        for at in 2..=stream.len() {
            let (got, replay) = joined(&stream, at);
            prop_assert_eq!(&got, &want, "joined after {} frames", at);
            for text in &replay {
                prop_assert!(text.len() <= MAX_TEXT, "a replay frame of {} bytes", text.len());
                let v: Value = serde_json::from_str(text).expect("a replay frame is JSON");
                if let Some(events) = v.get("events").and_then(Value::as_array)
                    && events.len() > 1
                {
                    prop_assert!(text.len() <= REPLAY_PART_BYTES, "a part of {} events is {} bytes", events.len(), text.len());
                }
            }
        }
    }
}

// ---- S13: the silence loop over time ----

/// How the leader behaves in a simulation: its beat timer's period (a hidden tab's is throttled) and how long its message
/// handler takes to answer a ping (`None`: it never answers, a stuck page), and from when it is stuck.
#[derive(Clone, Copy)]
struct Leader {
    beat_every: u64,
    answer_after: u64,
    stuck_from: u64,
}

/// What a simulation saw: when the follower went silent (if it did), how many pings it posted, and the last time it heard
/// its leader.
struct Run {
    silent_at: Option<u64>,
    pings: u64,
    last_heard: u64,
}

/// The follower's loop of `watch_leader` against `leader` until `end` (simulated ms). `late` is how late the follower's own
/// timer fires (0 on time; a throttled hidden tab's timers fire at the next whole minute).
fn simulate(leader: Leader, late: impl Fn(u64) -> u64, end: u64) -> Run {
    let relay = Relay::new(LEAD, TAG);
    let mut e = Election::start(true, true).0;
    assert_eq!(e.on_lock_answer(false), Act::Join);
    let mut g = Gate::new(TAG, ME);
    // The ack (at 0).
    let heard = |e: &mut Election, g: &mut Gate, raw: &str, now: u64| {
        g.on_message(raw);
        if g.acked() {
            e.on_ack();
        }
        if g.take_heard() {
            e.on_heard(now);
        }
    };
    for raw in relay.on_join(ME) {
        heard(&mut e, &mut g, &raw, 0);
    }
    let alive = |at: u64| at < leader.stuck_from;
    let mut events: Vec<(u64, u8)> = Vec::new(); // (time, 0 = beat, 1 = answer)
    // Half a period out of phase with the follower's ticks (a throttled follower and leader both fire at whole minutes).
    let mut next_beat = leader.beat_every / 2 + 1;
    let mut tick = 0u64;
    let mut pings = 0u64;
    let mut last_heard = 0u64;
    loop {
        let wait = if e.probing() {
            u64::try_from(PING_DEADLINE_MS).expect("positive")
        } else {
            u64::try_from(BEAT_INTERVAL_MS).expect("positive")
        };
        let due = tick + wait;
        let fire = due + late(due);
        // Every message of the leader before the follower's timer fires is handled first.
        while next_beat <= fire {
            if alive(next_beat) {
                events.push((next_beat, 0));
            }
            next_beat += leader.beat_every;
        }
        events.sort_unstable();
        let (now_due, later): (Vec<_>, Vec<_>) = events.iter().partition(|(t, _)| *t <= fire);
        events = later;
        for (t, _) in now_due {
            heard(&mut e, &mut g, &relay.on_beat(), t);
            last_heard = t;
        }
        if fire > end {
            return Run {
                silent_at: None,
                pings,
                last_heard,
            };
        }
        tick = fire;
        match e.on_tick(tick) {
            Act::Probe => {
                pings += 1;
                let ping = Envelope::Ping { from: ME.into() }.encode(TAG);
                let answer_at = tick + leader.answer_after;
                if alive(answer_at) {
                    for reply in relay.on_channel_message(&ping) {
                        assert!(
                            matches!(Envelope::decode(&reply, TAG), Some(Envelope::Beat { .. })),
                            "a ping's answer is a beat"
                        );
                        events.push((answer_at, 1));
                    }
                }
            }
            Act::Silent => {
                return Run {
                    silent_at: Some(tick),
                    pings,
                    last_heard,
                };
            }
            Act::None => {}
            other => panic!("unexpected act {other:?}"),
        }
        assert_eq!(e.mode(), Mode::Following);
    }
}

const HOUR: u64 = 3_600_000;

fn next_minute(due: u64) -> u64 {
    (60_000 - due % 60_000) % 60_000
}

/// S13: a healthy leader whose beat timer is throttled to once a minute (intensive throttling) but whose handler answers a
/// ping within anything under the deadline keeps its follower for hours, whether the follower's own timers are on time or
/// throttled too; the follower pings at most once per silence (about one per 25 s on time).
#[test]
fn a_throttled_leader_that_answers_pings_keeps_its_follower_for_hours() {
    for answer_after in [
        0u64,
        1,
        50,
        1_000,
        u64::try_from(PING_DEADLINE_MS).expect("positive") - 1,
    ] {
        for throttled_follower in [false, true] {
            let leader = Leader {
                beat_every: 60_000,
                answer_after,
                stuck_from: u64::MAX,
            };
            let run = if throttled_follower {
                simulate(leader, next_minute, 3 * HOUR)
            } else {
                simulate(leader, |_| 0, 3 * HOUR)
            };
            assert_eq!(
                run.silent_at, None,
                "answer after {answer_after} ms, throttled follower {throttled_follower}: a live leader was taken for gone"
            );
            assert!(
                run.pings <= 3 * HOUR / LEADER_SILENCE_MS + 1,
                "{} pings in three hours",
                run.pings
            );
            assert!(run.pings > 0, "the model never reached the ping");
        }
    }
}

/// S13: a leader that is stuck from any moment on (its handler never runs again) is taken for gone, by an on-time follower,
/// at most `LEADER_SILENCE_MS` + one check + `PING_DEADLINE_MS` (29 s) after the last message it sent, and never sooner than
/// the silence plus the deadline.
#[test]
fn a_stuck_leader_is_taken_for_gone_within_29_s_of_its_last_message() {
    let bound = LEADER_SILENCE_MS
        + u64::try_from(BEAT_INTERVAL_MS).expect("positive")
        + u64::try_from(PING_DEADLINE_MS).expect("positive");
    let least = LEADER_SILENCE_MS + u64::try_from(PING_DEADLINE_MS).expect("positive");
    for beat_every in [5_000u64, 7_000, 60_000] {
        for stuck_from in (0..200_000u64).step_by(1_373) {
            let leader = Leader {
                beat_every,
                answer_after: 3,
                stuck_from,
            };
            let run = simulate(leader, |_| 0, HOUR);
            let at = run.silent_at.unwrap_or_else(|| {
                panic!("beat {beat_every}, stuck at {stuck_from}: never detected")
            });
            let since = at - run.last_heard;
            assert!(
                since <= bound && since >= least,
                "beat {beat_every}, stuck at {stuck_from}: gone {since} ms after the last message (bounds {least}..={bound})"
            );
        }
    }
}

/// S13 ("late, never wrong"): an answer that comes after the deadline but before the follower's (throttled) check runs keeps
/// the follower, and so does a later check that finds the answer stale: it pings again rather than leaving.
#[test]
fn an_answer_after_the_deadline_but_before_a_late_check_keeps_the_follower() {
    let mut e = Election::start(true, true).0;
    e.on_lock_answer(false);
    e.on_ack();
    e.on_heard(0);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS), Act::Probe);
    let deadline = u64::try_from(PING_DEADLINE_MS).expect("positive");
    e.on_heard(LEADER_SILENCE_MS + deadline + 500);
    assert!(!e.probing(), "the answer ends the probe");
    assert_eq!(
        e.on_tick(LEADER_SILENCE_MS + 60_000),
        Act::Probe,
        "a check a minute late asks again"
    );
    assert_eq!(e.mode(), Mode::Following);
}

/// S13 race: a ping and the leader's step-down cross. The follower that pinged gets the leader's `close` (and so its one close),
/// and a beat that the old leader posted before its close, read after it, changes nothing.
#[test]
fn a_ping_that_crosses_the_leaders_close_ends_with_the_close_once() {
    let relay = Relay::new(LEAD, TAG);
    let mut e = Election::start(true, true).0;
    e.on_lock_answer(false);
    let mut g = Gate::new(TAG, ME);
    for raw in relay.on_join(ME) {
        g.on_message(&raw);
    }
    e.on_ack();
    assert!(g.take_heard());
    e.on_heard(0);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS), Act::Probe);
    assert_eq!(g.on_message(&relay.on_close(1001)), vec![Out::Close(1001)]);
    assert_eq!(e.on_leader_close(), Act::Abort);
    // The answer to the ping (posted by the leader's handler before it closed) comes late: ignored, no second close.
    let answer = relay.on_channel_message(&Envelope::Ping { from: ME.into() }.encode(TAG));
    for raw in answer {
        assert_eq!(g.on_message(&raw), Vec::<Out>::new());
    }
    assert_eq!(g.on_silence(), None);
    assert_eq!(e.on_tick(LEADER_SILENCE_MS + 10_000), Act::None);
}
