//! Tests with a fake source and a fake clock: no sleeps, no real time, no network (TEST-5). Waiting is on
//! conditions (`next().await` completing, a counted waker), never on time. Media time is the RTP
//! timestamp: `MS` ticks per millisecond.

#![expect(
    clippy::many_single_char_names,
    clippy::as_conversions,
    clippy::manual_is_multiple_of,
    clippy::arithmetic_side_effects,
    clippy::too_many_lines,
    clippy::items_after_statements,
    reason = "test fixtures: short names for frames and clocks, plain arithmetic on test numbers, and one long matrix test"
)]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::live::LiveEndReason;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};

use crate::{
    FRAME_OVERHEAD_BYTES, HubError, HubItem, LimitsError, LiveHub, LiveLimits, LiveLimitsInput,
    MAX_PARAM_SET_BYTES, Subscription,
};

#[derive(Default)]
struct FakeClock(AtomicU64);

impl FakeClock {
    fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

/// The hub owns its clock; the test keeps a handle to move it.
struct SharedClock(Arc<FakeClock>);

impl MonotonicClock for SharedClock {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.0.load(Ordering::SeqCst))
    }
}

const MIB: usize = 1024 * 1024;
const W: usize = 18 * MIB;
/// 90 kHz ticks per millisecond.
const MS: u32 = 90;

fn params(tag: u8) -> H264Params {
    H264Params::new(vec![0x67, tag], vec![0x68, tag])
}

fn frame(key: bool, rtp: u32, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(
        vec![0u8; len],
        key,
        rtp,
        Timestamp::from_unix_millis(0),
        p,
        disc,
    )
}

fn key(rtp: u32) -> Frame {
    frame(true, rtp, 100, None, false)
}

fn pf(rtp: u32) -> Frame {
    frame(false, rtp, 100, None, false)
}

fn limits(f: impl FnOnce(&mut LiveLimitsInput)) -> LiveLimits {
    let mut i = LiveLimitsInput {
        window_bytes: W as u64,
        ..LiveLimitsInput::default()
    };
    f(&mut i);
    // Per-principal and "of which" values may not exceed the total (core's coherence rule).
    i.max_streams_per_principal = i.max_streams_per_principal.min(i.max_streams);
    i.remote_streams = i.remote_streams.min(i.max_streams);
    i.remote_streams_per_principal = i.remote_streams_per_principal.min(i.remote_streams);
    LiveLimits::new(i).unwrap()
}

type Hub = LiveHub<SharedClock>;

fn hub_with(l: LiveLimits) -> (Hub, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::default());
    let cam = CameraId::new("cam-a").unwrap();
    (
        LiveHub::new(cam, StreamRole::Sub, l, SharedClock(Arc::clone(&clock))),
        clock,
    )
}

fn hub() -> (Hub, Arc<FakeClock>) {
    hub_with(limits(|_| {}))
}

/// Publishes `f` with the monotonic clock at `ms`.
fn at(h: &Hub, c: &FakeClock, ms: u64, f: Frame) {
    c.set(ms);
    h.publish(f);
}

fn drain(sub: &mut Subscription) -> Vec<HubItem> {
    // `End` repeats forever, so it ends the drain.
    let mut out = Vec::new();
    while let Some(item) = sub.try_next() {
        let end = matches!(item, HubItem::End(_));
        out.push(item);
        if end {
            break;
        }
    }
    out
}

/// `P<tag>` params (the second SPS byte), `S<n>` skipped, `K<seq>`/`d<seq>` key/delta frame, `E:<reason>`.
fn show(items: &[HubItem]) -> Vec<String> {
    items
        .iter()
        .map(|i| match i {
            HubItem::Params(p) => format!("P{}", p.sps.get(1).copied().unwrap_or(0)),
            HubItem::Skipped { frames } => format!("S{frames}"),
            HubItem::Frame(f) => format!(
                "{}{}",
                if f.frame().is_keyframe { "K" } else { "d" },
                f.seq()
            ),
            HubItem::End(r) => format!("E:{}", r.as_str()),
        })
        .collect()
}

fn seen(sub: &mut Subscription) -> Vec<String> {
    show(&drain(sub))
}

// ---- limits: validated by core, one cap per hub ----

#[test]
fn the_hub_uses_core_limits_and_refuses_a_window_below_the_floor() {
    let below = LiveLimitsInput {
        window_bytes: (18 * MIB - 1) as u64,
        ..LiveLimitsInput::default()
    };
    assert!(matches!(
        LiveLimits::new(below),
        Err(LimitsError::OutOfRange {
            key: "live.window_bytes",
            ..
        })
    ));
    let too_many = LiveLimitsInput {
        max_streams: 65,
        ..LiveLimitsInput::default()
    };
    assert!(matches!(
        LiveLimits::new(too_many),
        Err(LimitsError::OutOfRange {
            key: "live.max_streams",
            ..
        })
    ));
}

#[test]
fn subscribing_beyond_max_streams_is_refused_and_a_dropped_subscriber_frees_its_slot() {
    let (h, _) = hub_with(limits(|i| i.max_streams = 2));
    let a = h.subscribe().unwrap();
    let _b = h.subscribe().unwrap();
    assert_eq!(
        h.subscribe().err(),
        Some(HubError::TooManySubscribers { max: 2 })
    );
    assert_eq!(h.subscriber_count(), 2);
    drop(a);
    assert_eq!(h.subscriber_count(), 1);
    assert!(h.subscribe().is_ok());
}

#[test]
fn subscribing_to_a_closed_hub_is_refused_with_closed() {
    let (h, _) = hub();
    h.close();
    assert_eq!(h.subscribe().err(), Some(HubError::Closed));
}

// ---- join: params, the current GOP, then live ----

#[test]
fn a_new_subscriber_gets_params_then_the_current_gop_from_its_keyframe() {
    let (h, _) = hub();
    h.publish(key(0)); // 1: an older GOP's keyframe
    h.publish(frame(true, 3600, 100, Some(params(1)), false)); // 2
    h.publish(pf(7200)); // 3
    let mut s = h.subscribe().unwrap();
    // The window holds both keyframes' GOPs; the joiner starts at the current (latest) keyframe.
    assert_eq!(seen(&mut s), ["P1", "K2", "d3"]);
    h.publish(pf(10_800));
    assert_eq!(seen(&mut s), ["d4"]);
}

#[test]
fn a_subscriber_that_joins_before_any_keyframe_waits_and_starts_at_the_next_one() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    h.publish(pf(0)); // dropped: no keyframe yet
    assert!(s.try_next().is_none());
    h.publish(frame(true, 3600, 100, Some(params(2)), false));
    assert_eq!(seen(&mut s), ["P2", "K2"]);
    assert_eq!(s.skipped_total(), 0, "the join wait is not a skip");
}

#[test]
fn identical_params_on_a_later_keyframe_are_not_a_change() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    h.publish(frame(true, 0, 100, Some(params(1)), false));
    h.publish(frame(true, 3600, 100, Some(params(1)), false));
    assert_eq!(seen(&mut s), ["P1", "K1", "K2"]);
    assert_eq!(h.epoch(), 0);
}

#[tokio::test]
async fn a_parked_reader_gets_params_then_the_frame_and_the_close_does_not_lose_the_window() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    let task = tokio::spawn(async move {
        let first = s.next().await;
        let second = s.next().await;
        let third = s.next().await;
        (first, second, third)
    });
    tokio::task::yield_now().await; // let the reader park (a missed wake-up would hang)
    h.publish(frame(true, 0, 100, Some(params(1)), false));
    tokio::task::yield_now().await;
    h.close();
    let (first, second, third) = task.await.unwrap();
    assert!(matches!(first, HubItem::Params(_)));
    assert!(matches!(second, HubItem::Frame(_)));
    assert!(matches!(third, HubItem::End(LiveEndReason::Shutdown)));
}

#[tokio::test]
async fn a_publish_before_the_reader_parks_is_not_lost() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    h.publish(key(0));
    assert!(matches!(s.next().await, HubItem::Frame(_)));
}

#[tokio::test]
async fn close_wakes_a_reader_parked_on_an_empty_window() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    let task = tokio::spawn(async move { s.next().await });
    tokio::task::yield_now().await;
    h.close();
    assert!(matches!(
        task.await.unwrap(),
        HubItem::End(LiveEndReason::Shutdown)
    ));
}

struct CountWake(AtomicUsize);

impl Wake for CountWake {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// ADR 0008 / #403: a subscriber that only waits for a keyframe is not woken by frames the hub drops.
#[test]
fn a_reader_waiting_for_a_keyframe_is_not_woken_by_dropped_frames() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    let count = Arc::new(CountWake(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&count));
    let mut cx = Context::from_waker(&waker);
    let mut fut = Box::pin(s.next());
    assert!(fut.as_mut().poll(&mut cx).is_pending());
    h.publish(pf(0));
    h.publish(pf(3600));
    h.publish(frame(false, 7200, 100, None, true));
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        0,
        "dropped frames wake nobody"
    );
    h.publish(key(10_800));
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        1,
        "the keyframe wakes it once"
    );
    assert!(matches!(
        fut.as_mut().poll(&mut cx),
        Poll::Ready(HubItem::Frame(_))
    ));
}

// ---- the shared window: bounded memory (ADR 0008 section 1, 7) ----

/// 4-frame GOPs of 1 MiB frames, 100 GOPs: the retained bytes never pass `W`, and they are exactly the same
/// with 64 stalled subscribers as with none (no per-subscriber store).
#[test]
fn retained_memory_is_bounded_by_w_whatever_the_subscriber_count() {
    let run = |subs: usize| {
        let (h, c) = hub_with(limits(|i| i.max_streams = 64));
        let mut keep: Vec<Subscription> = (0..subs).map(|_| h.subscribe().unwrap()).collect();
        let mut trace = Vec::new();
        for n in 0..400u32 {
            at(
                &h,
                &c,
                u64::from(n) * 40,
                frame(n % 4 == 0, n * 3600, MIB, None, false),
            );
            assert!(h.retained_bytes() <= W, "step {n}: {}", h.retained_bytes());
            trace.push((h.retained_bytes(), h.retained_entries()));
        }
        // The stalled subscribers fell off the window (rule (a)) rather than pinning it.
        for s in &mut keep {
            assert!(matches!(
                drain(s).last(),
                Some(HubItem::End(
                    LiveEndReason::Lagged | LiveEndReason::Restarted
                ))
            ));
        }
        trace
    };
    let none = run(0);
    let many = run(64);
    assert_eq!(none, many, "memory does not depend on the subscriber count");
    assert!(
        none.iter().any(|&(b, _)| b > W / 2),
        "the window really filled"
    );
}

/// Subscribers hold no frame: a frame leaves memory when the window evicts it, even with stalled cursors.
#[test]
fn a_stalled_subscriber_pins_no_frame_after_the_window_evicts_it() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    // Read the first frame, keep nothing, stall.
    let HubItem::Frame(f) = s.try_next().unwrap() else {
        panic!("a frame")
    };
    let weak = Arc::downgrade(&f);
    drop(f);
    assert!(weak.upgrade().is_some(), "the window holds it");
    // Many GOPs later the first frame is evicted and freed although the subscriber still exists.
    for n in 1..2000u32 {
        at(
            &h,
            &c,
            u64::from(n) * 40,
            frame(n % 10 == 0, n * 3600, 1000, None, false),
        );
    }
    assert!(weak.upgrade().is_none(), "evicted and freed");
    assert!(matches!(
        s.try_next(),
        Some(HubItem::End(LiveEndReason::Lagged))
    ));
}

/// Window cap boundary (inclusive): two GOPs of one keyframe each fill `W` exactly and nothing is evicted;
/// one byte more and the older one goes.
#[test]
fn the_window_byte_cap_is_inclusive_and_evicts_whole_gops_beyond_it() {
    let exact = W / 2 - FRAME_OVERHEAD_BYTES;
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, exact, None, false));
    at(&h, &c, 40, frame(true, 3600, exact, None, false));
    assert_eq!(h.retained_bytes(), W);
    assert_eq!(h.retained_entries(), 2, "exactly W: nothing evicted");
    at(&h, &c, 80, frame(true, 7200, exact, None, false));
    assert_eq!(h.retained_entries(), 2, "the oldest GOP was evicted");

    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, exact + 1, None, false));
    at(&h, &c, 40, frame(true, 3600, exact, None, false));
    assert_eq!(
        h.retained_entries(),
        1,
        "one byte over W: the older GOP goes"
    );
    assert!(h.retained_bytes() <= W);
}

/// Window entry bound: a GOP of exactly `window_max_entries` fits; one more frame is an overrun.
#[test]
fn the_entry_bound_is_inclusive_and_an_overrun_ends_only_the_cursors_not_the_epoch() {
    let (h, c) = hub_with(limits(|i| {
        i.window_max_entries = 256;
        i.window_min_ms = 10_000;
    }));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    for n in 1..256u32 {
        at(&h, &c, u64::from(n), pf(n * 3600));
    }
    assert_eq!(h.retained_entries(), 256);
    assert!(s.try_next().is_some(), "still connected at the bound");
    at(&h, &c, 300, pf(256 * 3600)); // 257th entry of one GOP: overrun
    assert_eq!(h.retained_entries(), 0);
    assert_eq!(h.epoch(), 0, "an overrun is not an epoch end");
    let rest = seen(&mut s);
    assert_eq!(rest.last().map(String::as_str), Some("E:restarted"));
    // Publishing resumes with the next GOP, the old subscriber stays ended, a new one reads it.
    let mut s2 = h.subscribe().unwrap();
    at(&h, &c, 310, pf(257 * 3600)); // dropped, waiting for a keyframe
    at(&h, &c, 320, key(258 * 3600));
    let got = seen(&mut s2);
    assert_eq!(got, ["K259"]);
    assert_eq!(seen(&mut s), ["E:restarted"]);
}

/// Age bound: an entry is evicted when strictly older than `window_max_age_secs`; the current GOP older than
/// it is an overrun, an older GOP followed by another is just evicted.
#[test]
fn the_age_bound_evicts_an_old_gop_and_overruns_an_old_current_gop_exactly_at_the_boundary() {
    let l = limits(|i| {
        i.window_max_age_secs = 5;
        i.window_min_ms = 1000;
        i.source_stall_secs = 3;
    });
    // The current GOP alone.
    let (h, c) = hub_with(l);
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    at(&h, &c, 2500, pf(2500 * MS));
    at(&h, &c, 5000, pf(5000 * MS)); // age 5000 == bound: kept
    assert_eq!(h.retained_entries(), 3);
    assert!(s.try_next().is_some());
    at(&h, &c, 5001, pf(5001 * MS)); // 5001 > bound: overrun
    assert_eq!(h.retained_entries(), 0);
    assert_eq!(h.epoch(), 0);
    assert_eq!(seen(&mut s).last().map(String::as_str), Some("E:restarted"));

    // An older GOP with a newer one after it is evicted, not an overrun: the cursor at its start is off.
    for (last, first_gop_gone) in [(5000u64, false), (5001, true)] {
        let (h, c) = hub_with(l);
        let mut s = h.subscribe().unwrap();
        at(&h, &c, 0, key(0));
        at(&h, &c, 2500, key(2500 * MS));
        at(&h, &c, last, pf(5000 * MS));
        let got = seen(&mut s);
        if first_gop_gone {
            assert_eq!(got, ["E:lagged"], "older than the bound at {last} ms");
        } else {
            assert_eq!(
                got,
                ["K1", "K2", "d3"],
                "not older than the bound at {last} ms"
            );
        }
        assert_eq!(h.epoch(), 0);
    }
}

/// The time target: the oldest GOP goes when the window without it still spans `window_min_ms` before the
/// current GOP begins (`>=`), measured at each keyframe.
#[test]
fn the_time_target_evicts_the_oldest_gop_exactly_when_the_rest_spans_the_target() {
    // GOPs of one frame, 4 s apart: keys at 0, 4 s, 8 s.
    for (min_ms, kept) in [(4000u32, 2usize), (4001, 3)] {
        let (h, c) = hub_with(limits(|i| i.window_min_ms = min_ms));
        for n in 0..3u32 {
            at(&h, &c, u64::from(n) * 4000, key(n * 4000 * MS));
        }
        // At the third keyframe: current starts at 8 s, the second GOP at 4 s: span 4 s.
        assert_eq!(h.retained_entries(), kept, "window_min_ms {min_ms}");
    }
}

#[test]
fn a_frame_larger_than_the_whole_window_is_dropped_as_a_loss_and_keeps_what_is_retained() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, frame(false, 7200, W, None, false)); // W + overhead > W
    assert_eq!(h.retained_entries(), 2);
    at(&h, &c, 120, pf(10_800)); // dropped: waiting for a keyframe after the loss
    at(&h, &c, 160, key(14_400));
    assert_eq!(seen(&mut s), ["K1", "d2", "S2", "K5"]);
}

#[test]
fn a_frame_is_charged_by_capacity_not_length() {
    let (h, c) = hub();
    let mut data = Vec::with_capacity(5000);
    data.extend_from_slice(&[0u8; 10]);
    let f = Frame::new(data, true, 0, Timestamp::from_unix_millis(0), None, false);
    at(&h, &c, 0, f);
    assert_eq!(h.retained_bytes(), 5000 + FRAME_OVERHEAD_BYTES);
}

#[test]
fn the_parameter_sets_are_charged_once_against_the_window() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let one = 100 + FRAME_OVERHEAD_BYTES;
    let ps = 2 + 2 + FRAME_OVERHEAD_BYTES;
    assert_eq!(h.retained_bytes(), one + ps);
    at(&h, &c, 40, frame(false, 3600, 100, None, false));
    assert_eq!(h.retained_bytes(), 2 * one + ps, "once, not per frame");
}

// ---- lag rule (a): the cursor falls off the window ----

#[test]
fn a_cursor_that_falls_off_the_window_ends_lagged_exactly_when_its_entry_is_evicted() {
    let exact = W / 2 - FRAME_OVERHEAD_BYTES;
    // Two GOPs fill the window exactly: the cursor's entry (ord 0) is still there.
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, exact, None, false));
    at(&h, &c, 40, frame(true, 3600, exact, None, false));
    assert_eq!(seen(&mut s), ["K1", "K2"]);
    // A third evicts ord 0: a cursor still at ord 0 is off the window.
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, exact, None, false));
    at(&h, &c, 40, frame(true, 3600, exact, None, false));
    at(&h, &c, 80, frame(true, 7200, exact, None, false));
    assert_eq!(seen(&mut s), ["E:lagged"]);
    assert_eq!(seen(&mut s), ["E:lagged"], "End repeats");
    // A cursor that already read ord 0 is at ord 1, which the third frame leaves in place.
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, exact, None, false));
    at(&h, &c, 40, frame(true, 3600, exact, None, false));
    assert!(matches!(s.try_next(), Some(HubItem::Frame(_))));
    at(&h, &c, 80, frame(true, 7200, exact, None, false));
    assert_eq!(seen(&mut s), ["K2", "K3"]);
}

// ---- lag rule (b): persistence ----

/// 100 ms frames, 1 s GOPs and a 10 s time target (so rule (a) cannot fire first): a reader that never reads
/// trails `i * 9000` ticks at frame `i`. The threshold is `max(3 s, GOP) = 3 s`.
fn lag_hub() -> (Hub, Arc<FakeClock>) {
    hub_with(limits(|i| i.window_min_ms = 10_000))
}

fn tick_frame(h: &Hub, c: &FakeClock, i: u32) {
    let k = i % 10 == 0;
    at(
        h,
        c,
        u64::from(i) * 100,
        frame(k, i * 9000, 100, None, false),
    );
}

/// The last item of what is left to read, without any read before it (a read moves the cursor and the trail).
fn last_item(s: &mut Subscription) -> Option<String> {
    seen(s).pop()
}

/// The reader never reads. Frame 31 (3100 ms) is the first with a trail over 3 s, so the persistence clock
/// starts at 3100 ms and is met at exactly 6100 ms: not lagged at 6099, lagged at 6100 (each its own hub, so
/// nothing is read before the check).
#[test]
fn lag_persistence_is_met_exactly_lag_persist_secs_after_the_trail_passed_the_threshold() {
    for (check_ms, lagged) in [(6099u64, false), (6100, true)] {
        let (h, c) = lag_hub();
        let mut s = h.subscribe().unwrap();
        for i in 0..=60 {
            tick_frame(&h, &c, i); // up to 6000 ms
        }
        c.set(check_ms);
        h.tick();
        let last = last_item(&mut s);
        assert_eq!(
            last.as_deref() == Some("E:lagged"),
            lagged,
            "at {check_ms} ms: {last:?}"
        );
    }
}

/// A trail of exactly the threshold never lags however long it lasts (9 s here, inside the stall bound);
/// one tick over lags after exactly the persistence. No read happens before any check.
#[test]
fn a_trail_exactly_at_the_threshold_never_lags_and_one_tick_over_lags_after_the_persistence() {
    // Frame 30 at 3000 ms is the head: the trail is 3.0 s, equal to the threshold.
    let (h, c) = lag_hub();
    let mut s = h.subscribe().unwrap();
    for i in 0..=30 {
        tick_frame(&h, &c, i);
    }
    c.set(12_000);
    h.tick();
    assert_ne!(last_item(&mut s).as_deref(), Some("E:lagged"));

    // One tick over, from 12 000 ms: not lagged at 14 999, lagged at 15 000.
    for (check_ms, lagged) in [(14_999u64, false), (15_000, true)] {
        let (h, c) = lag_hub();
        let mut s = h.subscribe().unwrap();
        for i in 0..=30 {
            tick_frame(&h, &c, i);
        }
        at(
            &h,
            &c,
            12_000,
            frame(false, 30 * 9000 + 1, 100, None, false),
        );
        c.set(check_ms);
        h.tick();
        assert_eq!(
            last_item(&mut s).as_deref() == Some("E:lagged"),
            lagged,
            "at {check_ms} ms"
        );
    }
}

/// The join burst is exempt from rule (b): a joiner whose trail passes `max(3 s, GOP)` while it has not
/// drained its burst is not lagged by the persistence rule, only by the burst bound (10 s from the join).
/// 500 ms frames, 2 s GOPs: the joiner starts at the first keyframe and its trail passes 3 s at 3.5 s; the
/// persistence (3 s) would end it at 6.5 s.
#[test]
fn the_join_burst_is_exempt_from_the_persistence_rule_and_ends_only_at_the_burst_bound() {
    let l = limits(|i| i.window_min_ms = 10_000);
    for (end_ms, lagged) in [(9500u64, false), (10_000, false), (10_001, true)] {
        let (h, c) = hub_with(l);
        let frames = |upto: u64| {
            let mut t = 0u64;
            while t <= upto {
                let i = u32::try_from(t / 500).unwrap();
                at(&h, &c, t, frame(i % 4 == 0, i * 45_000, 100, None, false));
                t += 500;
            }
        };
        frames(0);
        let mut s = h.subscribe().unwrap(); // joined at 0 ms, burst: the keyframe
        frames(9500);
        if end_ms > 9500 {
            c.set(end_ms);
            h.tick();
        }
        let last = last_item(&mut s);
        assert_eq!(
            last.as_deref() == Some("E:lagged"),
            lagged,
            "at {end_ms} ms: {last:?}"
        );
    }
}

#[test]
fn a_reader_that_catches_up_resets_the_persistence_clock() {
    let (h, c) = lag_hub();
    let mut s = h.subscribe().unwrap();
    for i in 0..=40 {
        tick_frame(&h, &c, i); // over the threshold since frame 31 (3100 ms)
    }
    let _ = drain(&mut s); // caught up at 4000 ms
    tick_frame(&h, &c, 41); // trail is now 0: the clock resets
    // Not reading again.
    for i in 42..=100 {
        tick_frame(&h, &c, i);
    }
    // The trail passed 3 s again at frame 72 (7200 ms), so the lag is due at 10 200 ms. A clock that was not
    // reset at the catch-up (4100 ms) would have fired at 7200 ms.
    assert!(
        !matches!(drain(&mut s).last(), Some(HubItem::End(_))),
        "the clock was reset by the catch-up"
    );
}

#[test]
fn a_media_clock_step_that_the_cursor_catches_up_with_lags_nobody() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    for i in 0..10u32 {
        at(
            &h,
            &c,
            u64::from(i) * 100,
            frame(i == 0, i * 9000, 100, None, false),
        );
    }
    let _ = drain(&mut s);
    // A camera pause: the RTP clock jumps 5 s on the next frame.
    at(&h, &c, 1000, pf(9 * 9000 + 5 * 90_000));
    let _ = drain(&mut s); // the reader takes it at once: the trail collapses
    at(&h, &c, 1100, pf(9 * 9000 + 5 * 90_000 + 9000));
    let _ = drain(&mut s);
    // 3 s of wall time later, still connected.
    for i in 0..40u32 {
        at(
            &h,
            &c,
            1200 + u64::from(i) * 100,
            pf(9 * 9000 + 5 * 90_000 + (i + 2) * 9000),
        );
        let _ = drain(&mut s);
    }
    h.tick();
    assert!(s.try_next().is_none(), "still open and caught up");
}

/// The threshold is `max(3 s, current GOP)`: with 5 s GOPs a reader that trails by 4 s is within it for ever,
/// at the start of each GOP too (where the current GOP's own elapsed time is still short, so the previous
/// GOP's length must count).
#[test]
fn the_lag_threshold_is_the_longer_of_three_seconds_and_the_gop() {
    let (h, c) = hub_with(limits(|i| i.window_min_ms = 10_000));
    let mut s = h.subscribe().unwrap();
    let mut read = 0u32;
    for i in 0..40u32 {
        // 500 ms frames, a keyframe every 10 (5 s GOPs).
        at(
            &h,
            &c,
            u64::from(i) * 500,
            frame(i % 10 == 0, i * 45_000, 100, None, false),
        );
        // Keep the reader exactly 8 frames (4 s) behind the head.
        while i > 8 && read < i - 8 {
            assert!(matches!(s.try_next(), Some(HubItem::Frame(_))), "frame {i}");
            read += 1;
        }
    }
    // Every read above would have returned `End` had the reader lagged.
    assert_eq!(read, 31);
}

/// The epoch's clock starts at its first keyframe: deltas dropped before it do not count.
#[test]
fn deltas_dropped_before_the_first_keyframe_do_not_move_the_epoch_clock() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, pf(1000));
    at(&h, &c, 40, pf(4600));
    at(&h, &c, 80, key(8200));
    at(&h, &c, 120, pf(11_800));
    let d: Vec<u64> = drain(&mut s)
        .iter()
        .filter_map(|i| match i {
            HubItem::Frame(f) => Some(f.dts()),
            _ => None,
        })
        .collect();
    assert_eq!(d, [0, 3600]);
    // A params delta that ends the epoch, then a keyframe: that keyframe is time 0.
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    at(&h, &c, 40, frame(false, 3600, 100, Some(params(2)), false));
    let mut t = h.subscribe().unwrap();
    at(&h, &c, 80, key(7200));
    let HubItem::Frame(f) = drain(&mut t)
        .into_iter()
        .find(|i| matches!(i, HubItem::Frame(_)))
        .unwrap()
    else {
        panic!("frame")
    };
    assert_eq!(f.dts(), 0);
}

/// The epoch's media clock: 0 at its first frame, counting through a loss, restarted by an epoch end.
#[test]
fn media_time_counts_through_a_loss_and_restarts_with_each_epoch() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    let dts = |s: &mut Subscription| -> Vec<u64> {
        drain(s)
            .iter()
            .filter_map(|i| match i {
                HubItem::Frame(f) => Some(f.dts()),
                _ => None,
            })
            .collect()
    };
    at(&h, &c, 0, key(1000));
    at(&h, &c, 40, frame(false, 4600, 100, None, true)); // loss, dropped, still counted
    at(&h, &c, 80, pf(8200)); // dropped
    at(&h, &c, 120, key(11_800));
    assert_eq!(dts(&mut s), [0, 10_800]);
    // A stall ends the epoch: the next epoch starts at 0 again.
    c.set(20_000);
    h.tick();
    let mut t = h.subscribe().unwrap();
    at(&h, &c, 20_100, key(500_000));
    at(&h, &c, 20_140, pf(503_600));
    assert_eq!(dts(&mut t), [0, 3600]);
}

// ---- the join burst ----

#[test]
fn a_joiner_must_drain_its_burst_within_join_burst_secs_strictly() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 1000, pf(90_000));
    let mut s = h.subscribe().unwrap(); // burst: K1 and d2, joined at 1000 ms
    at(&h, &c, 3000, pf(180_000));
    at(&h, &c, 6000, pf(270_000));
    at(&h, &c, 9000, pf(360_000));
    c.set(1000 + 10_000);
    h.tick(); // 10.000 s: still within
    assert!(
        !matches!(s.try_next(), Some(HubItem::End(_))),
        "at the bound"
    );
    c.set(1000 + 10_001);
    h.tick();
    let rest = seen(&mut s);
    assert_eq!(
        rest.last().map(String::as_str),
        Some("E:lagged"),
        "{rest:?}"
    );
}

#[test]
fn a_joiner_that_drained_its_burst_is_not_lagged_by_the_burst_bound() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 1000, pf(90_000));
    let mut s = h.subscribe().unwrap();
    let _ = drain(&mut s);
    at(&h, &c, 9000, pf(180_000));
    at(&h, &c, 15_000, pf(270_000));
    let _ = drain(&mut s);
    c.set(25_000);
    h.publish(pf(360_000)); // 24 s after the join
    assert!(!matches!(s.try_next(), Some(HubItem::End(_))));
}

// ---- epochs ----

#[test]
fn a_params_change_ends_every_subscriber_and_the_next_epoch_starts_at_the_next_keyframe() {
    let (h, c) = hub();
    let mut a = h.subscribe().unwrap();
    let mut b = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    at(&h, &c, 40, pf(3600));
    // A delta frame carrying new params: the epoch ends, the frame is dropped, the params are held.
    at(&h, &c, 80, frame(false, 7200, 100, Some(params(2)), false));
    assert_eq!(h.epoch(), 1);
    assert_eq!(h.retained_entries(), 0, "the window is cleared");
    for s in [&mut a, &mut b] {
        assert_eq!(
            seen(s),
            ["E:restarted"],
            "unread frames are not delivered after an epoch end"
        );
    }
    at(&h, &c, 120, pf(10_800)); // still waiting for the keyframe
    assert_eq!(h.retained_entries(), 0);
    let mut d = h.subscribe().unwrap();
    at(&h, &c, 160, key(14_400)); // the keyframe starts the epoch with the held params
    assert_eq!(seen(&mut d), ["P2", "K5"]);
}

/// Replaces #299's "params that changed while the reader skipped arrive before its resume keyframe": under
/// ADR 0008 a reader that is behind a params change does not resume, it ends `Restarted` (MSE cannot switch
/// codec parameters mid-stream), so it can never see the new params under the old init segment.
#[test]
fn a_reader_behind_a_params_change_ends_instead_of_receiving_the_new_params() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    assert!(matches!(s.try_next(), Some(HubItem::Params(_))));
    assert!(matches!(s.try_next(), Some(HubItem::Frame(_))));
    for t in 1..=4u32 {
        at(&h, &c, u64::from(t) * 40, pf(t * 3600));
    }
    at(
        &h,
        &c,
        200,
        frame(true, 5 * 3600, 100, Some(params(2)), false),
    );
    assert_eq!(
        seen(&mut s),
        ["E:restarted"],
        "the four unread deltas are not delivered either"
    );
}

#[test]
fn a_keyframe_carrying_new_params_starts_the_new_epoch_at_once() {
    let (h, c) = hub();
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let _ = drain(&mut a);
    at(&h, &c, 40, frame(true, 3600, 100, Some(params(2)), false));
    assert_eq!(seen(&mut a), ["E:restarted"]);
    let mut b = h.subscribe().unwrap();
    assert_eq!(seen(&mut b), ["P2", "K2"]);
}

#[test]
fn the_first_params_of_a_stream_without_any_are_not_a_change_before_the_first_frame() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    assert_eq!(h.epoch(), 0);
}

#[test]
fn params_arriving_on_a_running_paramless_stream_end_the_epoch() {
    let (h, c) = hub();
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, frame(true, 3600, 100, Some(params(1)), false));
    assert_eq!(h.epoch(), 1);
    assert_eq!(seen(&mut a), ["E:restarted"]);
}

#[test]
fn a_source_stall_ends_the_epoch_as_source_lost_strictly_after_source_stall_secs() {
    let (h, c) = hub();
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    c.set(10_000);
    h.tick();
    assert_eq!(h.epoch(), 0, "10 s is within the bound");
    c.set(10_001);
    h.tick();
    assert_eq!(h.epoch(), 1);
    assert_eq!(seen(&mut a), ["E:source_lost"]);
    c.set(20_000);
    h.tick();
    assert_eq!(h.epoch(), 1, "one stall ends one epoch");
}

#[test]
fn a_stall_seen_by_the_next_frame_alone_ends_the_epoch_and_the_kept_params_survive() {
    let (h, c) = hub();
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    at(&h, &c, 10_000, pf(900_000)); // exactly the bound: no stall; a delta joins the GOP
    assert_eq!(h.epoch(), 0);
    at(&h, &c, 20_001, key(1_800_000)); // 10.001 s later
    assert_eq!(h.epoch(), 1);
    assert_eq!(
        seen(&mut a).last().map(String::as_str),
        Some("E:source_lost")
    );
    // The params were not re-sent (ingest sends them once): the new epoch uses the kept ones.
    let mut b = h.subscribe().unwrap();
    assert_eq!(seen(&mut b), ["P1", "K3"]);
}

#[test]
fn a_subscriber_joining_during_a_stall_is_not_ended_by_the_next_frame() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    c.set(11_000);
    h.tick(); // the stall ended the epoch
    let mut late = h.subscribe().unwrap();
    at(&h, &c, 12_000, key(1_000_000));
    assert_eq!(seen(&mut late), ["P1", "K2"]);
}

/// A join after the stall bound is an event of the hub: the joiner is not served the dead epoch.
#[test]
fn a_join_after_the_stall_bound_is_not_served_the_dead_epoch() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    c.set(10_000);
    let mut ok = h.subscribe().unwrap(); // 10.000 s: still inside the bound
    assert_eq!(seen(&mut ok), ["P1", "K1"]);
    c.set(10_001);
    let mut late = h.subscribe().unwrap();
    assert_eq!(h.epoch(), 1);
    at(&h, &c, 10_500, key(900_000));
    assert_eq!(seen(&mut late), ["P1", "K2"]);
}

/// `W` is a hard cap on the parameter sets too: a set whose buffer capacity is charged above `W` is rejected
/// like an oversize one (the epoch ends, nothing is stored).
#[test]
fn a_parameter_set_charged_above_w_is_rejected_and_one_exactly_at_w_is_kept() {
    // The set is charged `capacity + FRAME_OVERHEAD_BYTES`; the keyframe (0 bytes) another overhead.
    let spare = |charge: usize| {
        let mut sps = Vec::with_capacity(charge - FRAME_OVERHEAD_BYTES);
        sps.extend_from_slice(&[0x67, 1]);
        H264Params::new(sps, Vec::new())
    };
    let (h, c) = hub();
    at(
        &h,
        &c,
        0,
        frame(true, 0, 0, Some(spare(W - FRAME_OVERHEAD_BYTES)), false),
    );
    assert_eq!(h.retained_bytes(), W, "set and frame charge exactly W");
    // Exactly W for the set alone: kept (the keyframe no longer fits and is dropped as oversize).
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 0, Some(spare(W)), false));
    assert_eq!((h.epoch(), h.retained_bytes()), (0, W));
    // One byte more: rejected, the epoch ends, nothing is stored.
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(spare(W + 1)), false));
    assert_eq!(h.epoch(), 1);
    assert_eq!(h.retained_bytes(), 0);
    assert_eq!(seen(&mut s), ["E:restarted"]);
}

#[test]
fn an_oversize_parameter_set_ends_the_epoch_is_not_stored_and_forgets_the_old_params() {
    for (sps, pps) in [(MAX_PARAM_SET_BYTES + 1, 2), (2, MAX_PARAM_SET_BYTES + 1)] {
        let (h, c) = hub();
        let mut a = h.subscribe().unwrap();
        at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
        let bad = H264Params::new(vec![0x67; sps], vec![0x68; pps]);
        at(&h, &c, 40, frame(true, 3600, 100, Some(bad), false));
        assert_eq!(h.epoch(), 1);
        assert_eq!(h.retained_entries(), 0, "the rejected frame is not stored");
        assert_eq!(seen(&mut a).last().map(String::as_str), Some("E:restarted"));
        // The same for a joiner and an existing reader: the next keyframe has no params to send.
        let mut j = h.subscribe().unwrap();
        at(&h, &c, 80, key(7200));
        assert_eq!(seen(&mut j), ["K3"]);
    }
}

#[test]
fn params_at_the_size_limit_are_accepted() {
    let (h, c) = hub();
    let ok = H264Params::new(
        vec![0x67; MAX_PARAM_SET_BYTES],
        vec![0x68; MAX_PARAM_SET_BYTES],
    );
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(ok), false));
    assert_eq!(h.epoch(), 0);
    assert_eq!(seen(&mut a), ["P103", "K1"]);
}

// ---- loss ----

#[test]
fn a_discontinuity_on_a_delta_drops_frames_until_the_next_keyframe_and_keeps_the_epoch() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false)); // 1
    at(&h, &c, 40, pf(3600)); // 2
    at(&h, &c, 80, frame(false, 7200, 100, None, true)); // 3: loss
    at(&h, &c, 120, pf(10_800)); // 4: dropped
    at(&h, &c, 160, key(14_400)); // 5
    at(&h, &c, 200, pf(18_000)); // 6
    assert_eq!(h.epoch(), 0);
    assert_eq!(seen(&mut s), ["P1", "K1", "d2", "S2", "K5", "d6"]);
    assert_eq!(s.skipped_total(), 2);
}

#[test]
fn a_joiner_during_the_lost_interval_gets_the_valid_prefix_then_the_next_keyframe() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, frame(false, 7200, 100, None, true)); // loss
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 120, key(10_800));
    assert_eq!(seen(&mut s), ["K1", "d2", "S1", "K4"]);
}

#[test]
fn a_keyframe_with_a_discontinuity_is_kept_and_the_epoch_continues() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, frame(true, 3600, 100, None, true));
    assert_eq!(h.epoch(), 0);
    assert_eq!(seen(&mut s), ["K1", "K2"]);
}

#[test]
fn pending_skips_are_reported_before_the_end_at_close() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, frame(false, 3600, 100, None, true)); // loss: 2 dropped...
    at(&h, &c, 80, pf(7200)); // ...and 3
    h.close();
    assert_eq!(seen(&mut s), ["K1", "S2", "E:shutdown"]);
}

#[test]
fn media_time_keeps_running_through_a_loss() {
    // A frame dropped in a loss still advances the media clock: after the loss the age/lag maths see real
    // time. Observable: a reader ahead of a 5 s hole is not marked lagged by a clock that did not move.
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    at(&h, &c, 100, frame(false, 9000, 100, None, true)); // loss
    at(&h, &c, 200, pf(9000 * 2)); // dropped
    at(&h, &c, 300, key(9000 * 3));
    assert_eq!(seen(&mut s), ["K1", "S2", "K4"]);
}

// ---- close and handles ----

#[test]
fn close_drains_the_window_then_ends_every_time_and_ignores_later_frames() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, pf(3600));
    h.close();
    h.publish(pf(7200));
    assert_eq!(seen(&mut s), ["K1", "d2", "E:shutdown"]);
    assert_eq!(seen(&mut s), ["E:shutdown"]);
    assert_eq!(h.published(), 2);
}

#[test]
fn a_cloned_producer_publishes_to_the_same_subscribers() {
    let (h, _) = hub();
    let h2 = h.clone();
    let mut s = h.subscribe().unwrap();
    h2.publish(key(0));
    assert_eq!(seen(&mut s), ["K1"]);
}

#[test]
fn dropping_every_producer_handle_closes_the_hub_but_one_clone_keeps_it_open() {
    let (h, _) = hub();
    let h2 = h.clone();
    let mut s = h.subscribe().unwrap();
    drop(h);
    assert!(s.try_next().is_none(), "a clone is still a producer");
    drop(h2);
    assert_eq!(seen(&mut s), ["E:source_lost"]);
}

/// Carried from PR #401: a subscriber-side handle (a server holds one for subscribing) must not keep the
/// hub open after the source drops.
#[test]
fn a_subscriber_handle_does_not_keep_the_hub_open() {
    let (h, _) = hub();
    let handle = h.handle();
    let mut s = handle.subscribe().unwrap();
    drop(h);
    assert_eq!(seen(&mut s), ["E:source_lost"]);
    assert_eq!(handle.subscribe().err(), Some(HubError::Closed));
}

#[tokio::test]
async fn dropping_the_last_producer_wakes_a_parked_reader() {
    let (h, _) = hub();
    let mut s = h.handle().subscribe().unwrap();
    let task = tokio::spawn(async move { s.next().await });
    tokio::task::yield_now().await;
    drop(h);
    assert!(matches!(
        task.await.unwrap(),
        HubItem::End(LiveEndReason::SourceLost)
    ));
}

// ---- sharing, clock ----

#[test]
fn subscribers_share_one_allocation_per_frame() {
    let (h, _) = hub();
    let mut a = h.subscribe().unwrap();
    let mut b = h.subscribe().unwrap();
    h.publish(key(0));
    let (HubItem::Frame(x), HubItem::Frame(y)) = (a.try_next().unwrap(), b.try_next().unwrap())
    else {
        panic!("frames");
    };
    assert!(Arc::ptr_eq(&x, &y));
    assert!(
        x.frame().params.is_none(),
        "params are not stored per frame"
    );
}

#[test]
fn frames_are_stamped_with_the_injected_monotonic_clock() {
    let (h, c) = hub();
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 1234, key(0));
    let HubItem::Frame(f) = s.try_next().unwrap() else {
        panic!("frame")
    };
    assert_eq!(f.at(), MonoMs::from_millis(1234));
}

/// A clock that replays a script, so a later reading can be earlier than a previous one.
struct ScriptClock(Mutex<Vec<u64>>);

impl MonotonicClock for ScriptClock {
    fn now(&self) -> MonoMs {
        let mut v = self.0.lock().unwrap();
        MonoMs::from_millis(if v.is_empty() { 0 } else { v.remove(0) })
    }
}

#[test]
fn a_later_seq_that_read_an_earlier_clock_value_gets_the_last_stamp() {
    let cam = CameraId::new("cam-a").unwrap();
    let h = LiveHub::new(
        cam,
        StreamRole::Main,
        limits(|_| {}),
        ScriptClock(Mutex::new(vec![0, 50, 40, 60])),
    );
    let mut s = h.subscribe().unwrap();
    h.publish(key(0));
    h.publish(pf(3600));
    h.publish(pf(7200));
    let stamps: Vec<u64> = drain(&mut s)
        .iter()
        .filter_map(|i| match i {
            HubItem::Frame(f) => Some(f.at().as_millis()),
            _ => None,
        })
        .collect();
    assert_eq!(stamps, [50, 50, 60]);
}

// ---- invariant matrix (TEST-9): arbitrary publish/read interleavings ----

/// A small deterministic generator; the matrix is reproducible and needs no dependency.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

/// Per reader: its frames start at a keyframe, `seq` rises, every gap is reported by exactly one `Skipped`
/// of the gap's size and is followed by a keyframe, `Params` precede the first frame, and `End` is final.
/// The hub stays within `W` and the entry bound after every publish.
#[test]
fn matrix_window_and_cursor_invariants_hold_for_arbitrary_interleavings() {
    let mut ended_lagged = 0u32;
    let mut skips = 0u32;
    for seed in 0..40u64 {
        for entries in [256u32, 300, 1000] {
            let (h, c) = hub_with(limits(|i| {
                i.window_max_entries = entries;
                i.max_streams = 3;
            }));
            let mut rng = Lcg(seed);
            let mut subs: Vec<Subscription> = (0..2).map(|_| h.subscribe().unwrap()).collect();
            #[derive(Default, Clone)]
            struct R {
                last: Option<u64>,
                owed: u64,
                params: bool,
                ended: bool,
                need_key: bool,
            }
            let mut st = vec![R::default(); 2];
            let (mut n, mut ms, mut tag) = (0u32, 0u64, 0u8);
            for _ in 0..500 {
                let r = rng.next();
                for _ in 0..=(r % 6) {
                    let k = rng.next();
                    let len = if k.is_multiple_of(40) { 6 * MIB } else { 200 };
                    // About 1 in 60 frames changes the params, 1 in 15 is a loss, 1 in 8 a keyframe.
                    let p = (k % 60 == 7).then(|| {
                        tag = tag.wrapping_add(1);
                        params(tag)
                    });
                    n += 1;
                    ms += 40 + (k % 3) * 20;
                    at(&h, &c, ms, frame(k % 8 == 0, n * 3600, len, p, k % 15 == 1));
                    assert!(h.retained_bytes() <= W);
                    assert!(h.retained_entries() <= entries as usize);
                }
                for (i, s) in subs.iter_mut().enumerate() {
                    let take = if i == 0 { rng.next() % 9 } else { 50 };
                    let Some(r) = st.get_mut(i) else { break };
                    for _ in 0..take {
                        let Some(item) = s.try_next() else { break };
                        assert!(!r.ended || matches!(item, HubItem::End(_)), "End is final");
                        match item {
                            HubItem::Params(_) => {
                                assert!(!r.params, "params once per subscription");
                                r.params = true;
                            }
                            HubItem::Skipped { frames } => {
                                skips += 1;
                                r.owed = frames;
                                r.need_key = true;
                            }
                            HubItem::Frame(f) => {
                                let seq = f.seq();
                                if let Some(prev) = r.last {
                                    assert!(seq > prev);
                                    let gap = seq - prev - 1;
                                    assert_eq!(
                                        r.owed, gap,
                                        "seed {seed}: every gap is reported exactly"
                                    );
                                    if gap > 0 {
                                        assert!(f.frame().is_keyframe, "resume at a keyframe");
                                    }
                                } else {
                                    assert!(f.frame().is_keyframe, "starts at a keyframe");
                                }
                                r.owed = 0;
                                r.need_key = false;
                                r.last = Some(seq);
                            }
                            HubItem::End(e) => {
                                if e == LiveEndReason::Lagged {
                                    ended_lagged += 1;
                                }
                                r.ended = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(skips > 0, "the matrix reached the loss path");
    assert!(ended_lagged > 0, "the matrix reached the lag path");
}
