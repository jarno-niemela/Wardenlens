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
use wardenlens_core::live::{LiveEndReason, Mode};
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};

use crate::{
    FRAME_OVERHEAD_BYTES, HubError, HubItem, LimitsError, LiveHub, LiveLimits, LiveLimitsInput,
    MAX_PARAM_SET_BYTES, Subscription,
};

#[derive(Default)]
pub(crate) struct FakeClock(pub(crate) AtomicU64);

impl FakeClock {
    pub(crate) fn set(&self, ms: u64) {
        self.0.store(ms, Ordering::SeqCst);
    }
}

/// The hub owns its clock; the test keeps a handle to move it.
pub(crate) struct SharedClock(Arc<FakeClock>);

impl MonotonicClock for SharedClock {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.0.load(Ordering::SeqCst))
    }
}

pub(crate) const MIB: usize = 1024 * 1024;
pub(crate) const W: usize = 18 * MIB;
/// 90 kHz ticks per millisecond.
pub(crate) const MS: u32 = 90;

/// Valid parameter sets (a real SPS); the tag distinguishes them by the last PPS byte.
pub(crate) fn params(tag: u8) -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80, tag],
    )
}

/// An AVCC access unit of exactly `len` bytes (one NAL: an IDR slice or a P slice), capacity `len`.
pub(crate) fn avcc(key: bool, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    if len >= 6 {
        v.extend_from_slice(&u32::try_from(len - 4).unwrap().to_be_bytes());
        v.extend_from_slice(&[if key { 0x65 } else { 0x41 }, if key { 0x88 } else { 0xc0 }]);
    }
    v.resize(len, 0);
    v
}

/// A frame of `len` bytes. `None` params means the stream's usual ones (`params(1)`), as the hub refuses
/// a frame without any before its first init segment; `bare` sends none.
pub(crate) fn frame(key: bool, rtp: u32, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    bare(key, rtp, len, Some(p.unwrap_or_else(|| params(1))), disc)
}

pub(crate) fn bare(key: bool, rtp: u32, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(
        avcc(key, len),
        key,
        rtp,
        Timestamp::from_unix_millis(0),
        p,
        disc,
    )
}

pub(crate) fn key(rtp: u32) -> Frame {
    frame(true, rtp, 100, None, false)
}

pub(crate) fn pf(rtp: u32) -> Frame {
    frame(false, rtp, 100, None, false)
}

pub(crate) fn limits(f: impl FnOnce(&mut LiveLimitsInput)) -> LiveLimits {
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

pub(crate) type Hub = LiveHub<SharedClock>;

pub(crate) fn hub_with(l: LiveLimits) -> (Hub, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::default());
    let cam = CameraId::new("cam-a").unwrap();
    (
        LiveHub::new(cam, StreamRole::Sub, l, SharedClock(Arc::clone(&clock))),
        clock,
    )
}

pub(crate) fn hub() -> (Hub, Arc<FakeClock>) {
    hub_with(limits(|_| {}))
}

/// Publishes `f` with the monotonic clock at `ms`.
pub(crate) fn at(h: &Hub, c: &FakeClock, ms: u64, f: Frame) {
    c.set(ms);
    h.publish(f);
}

pub(crate) fn drain(sub: &mut Subscription) -> Vec<HubItem> {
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

/// `K<seq>`/`d<seq>` key/delta fragment (its `mfhd` number), `E:<reason>`.
pub(crate) fn show(items: &[HubItem]) -> Vec<String> {
    items
        .iter()
        .map(|i| match i {
            HubItem::Fragment(f) => format!("{}{}", if f.is_sync() { "K" } else { "d" }, f.seq()),
            HubItem::End(r) => format!("E:{}", r.as_str()),
        })
        .collect()
}

pub(crate) fn seen(sub: &mut Subscription) -> Vec<String> {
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
    let (h, c) = hub_with(limits(|i| i.max_streams = 2));
    at(&h, &c, 0, key(0));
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

/// The analysis is a subscriber, but no viewer (ADR 0017 section 1): it takes no place, and gives none either.
#[test]
fn a_subscriber_of_the_process_costs_no_viewer_its_place() {
    let clock = Arc::new(FakeClock::default());
    let h = LiveHub::new(
        CameraId::new("cam-a").unwrap(),
        StreamRole::Sub,
        limits(|i| i.max_streams = 1),
        SharedClock(Arc::clone(&clock)),
    );
    at(&h, &clock, 0, key(0));
    let full = Some(HubError::TooManySubscribers { max: 1 });
    let analysis = h.handle().in_process().clone().subscribe().unwrap();
    let viewer = h.subscribe().unwrap();
    assert_eq!(h.subscribe().err(), full);
    drop(analysis);
    assert_eq!(h.subscribe().err(), full);
    let _analysis = h.handle().in_process().subscribe().unwrap();
    drop(viewer);
    assert!(h.subscribe().is_ok());
}

#[test]
fn subscribing_to_a_closed_hub_is_refused_with_closed() {
    let (h, _) = hub();
    h.close();
    assert_eq!(h.subscribe().err(), Some(HubError::Closed));
}

// ---- join: init, the current GOP, then live ----

/// ADR 0008 section 1 hub entry: the window holds fragments, one per access unit, held back by one frame to
/// learn its duration. A joiner starts at the current (latest) keyframe.
#[test]
fn a_new_subscriber_gets_the_init_then_the_current_gop_from_its_keyframe() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, key(7200)); // an older GOP is [K1 d2], the current one starts here
    at(&h, &c, 120, pf(10_800));
    let mut s = h.subscribe().unwrap();
    assert_eq!(seen(&mut s), ["K3"]);
    assert_eq!(s.init().mime, "video/mp4; codecs=\"avc1.42c00a\"");
    assert_eq!(&s.init().init_segment[4..8], b"ftyp");
    at(&h, &c, 160, pf(14_400));
    assert_eq!(seen(&mut s), ["d4"]);
}

/// ADR 0008 section 1 (init gate, #403 left the permissive path open): no parameter sets, no init segment, no
/// epoch; a frame without them before the first init is refused and does not start the clock.
#[test]
fn a_frame_without_params_before_the_first_init_is_refused() {
    let (h, c) = hub();
    assert_eq!(h.subscribe().err(), Some(HubError::NotStarted));
    at(&h, &c, 0, bare(true, 0, 100, None, false));
    at(&h, &c, 40, bare(false, 3600, 100, None, false));
    assert_eq!(
        (h.retained_entries(), h.retained_bytes(), h.epoch()),
        (0, 0, 0)
    );
    assert_eq!(h.published(), 2, "refused frames are still counted");
    assert_eq!(h.subscribe().err(), Some(HubError::NotStarted));
    // The first frame with parameter sets starts the epoch; the earlier refusals did not move its clock.
    at(&h, &c, 80, key(900_000));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 120, pf(903_600));
    let HubItem::Fragment(f) = s.try_next().unwrap() else {
        panic!("a fragment")
    };
    assert_eq!((f.tfdt(), f.seq()), (0, 1));
}

#[test]
fn a_subscriber_that_joins_before_any_delta_arrives_waits_and_starts_at_the_next_fragment() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    assert!(s.try_next().is_none(), "the keyframe is held back");
    at(&h, &c, 40, pf(3600));
    assert_eq!(seen(&mut s), ["K1"]);
}

#[test]
fn identical_params_on_a_later_keyframe_are_not_a_change() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, frame(true, 3600, 100, Some(params(1)), false));
    assert_eq!(seen(&mut s), ["K1"]);
    assert_eq!(h.epoch(), 0);
}

#[tokio::test]
async fn a_parked_reader_gets_the_fragments_and_the_close_does_not_lose_the_window() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    let task = tokio::spawn(async move {
        let first = s.next().await;
        let second = s.next().await;
        (first, second)
    });
    tokio::task::yield_now().await; // let the reader park (a missed wake-up would hang)
    at(&h, &c, 40, pf(3600)); // releases the keyframe's fragment
    tokio::task::yield_now().await;
    h.close();
    let (first, second) = task.await.unwrap();
    assert!(matches!(first, HubItem::Fragment(_)));
    assert!(matches!(second, HubItem::End(LiveEndReason::Shutdown)));
}

#[tokio::test]
async fn a_publish_before_the_reader_parks_is_not_lost() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    assert!(matches!(s.next().await, HubItem::Fragment(_)));
}

#[tokio::test]
async fn close_wakes_a_reader_parked_on_an_empty_window() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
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
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, pf(3600));
    let mut s = h.subscribe().unwrap();
    assert!(matches!(s.try_next(), Some(HubItem::Fragment(_)))); // K1
    let count = Arc::new(CountWake(AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&count));
    let mut cx = Context::from_waker(&waker);
    let mut fut = Box::pin(s.next());
    assert!(fut.as_mut().poll(&mut cx).is_pending());
    at(&h, &c, 80, frame(false, 7200, 100, None, true)); // a loss: dropped
    at(&h, &c, 120, pf(10_800)); // dropped, waiting for a keyframe
    at(&h, &c, 160, pf(14_400)); // dropped
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        0,
        "dropped frames wake nobody"
    );
    at(&h, &c, 200, key(18_000)); // releases the held frame, which spans the gap
    assert_eq!(
        count.0.load(Ordering::SeqCst),
        1,
        "the keyframe wakes it once"
    );
    assert!(matches!(
        fut.as_mut().poll(&mut cx),
        Poll::Ready(HubItem::Fragment(_))
    ));
}

// ---- the shared window: bounded memory (ADR 0008 section 1, 7) ----

/// 4-frame GOPs of 1 MiB frames, 100 GOPs: the retained bytes never pass `W`, and they are exactly the same
/// with 64 stalled subscribers as with none (no per-subscriber store).
#[test]
fn retained_memory_is_bounded_by_w_whatever_the_subscriber_count() {
    let run = |subs: usize| {
        let (h, c) = hub_with(limits(|i| i.max_streams = 64));
        at(&h, &c, 0, frame(true, 0, MIB, None, false));
        let mut keep: Vec<Subscription> = (0..subs).map(|_| h.subscribe().unwrap()).collect();
        let mut trace = Vec::new();
        for n in 1..400u32 {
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

/// Subscribers hold no fragment: one leaves memory when the window evicts it, even with stalled cursors.
#[test]
fn a_stalled_subscriber_pins_no_fragment_after_the_window_evicts_it() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    // Read the first fragment, keep nothing, stall.
    let HubItem::Fragment(f) = s.try_next().unwrap() else {
        panic!("a fragment")
    };
    let weak = Arc::downgrade(&f);
    drop(f);
    assert!(weak.upgrade().is_some(), "the window holds it");
    // Many GOPs later the first fragment is evicted and freed although the subscriber still exists.
    for n in 2..2000u32 {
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

/// Capacity slack of a fragment buffer over its access unit (the box headers).
const FRAG_SLACK: usize = 128;
/// Frame lengths `[l, l, l + 1]` of three one-frame GOPs such that, after the third push, two fragments, the
/// frame the writer holds and the parameter set (7-byte SPS, 5-byte PPS) fill `W` exactly. (Three frames
/// because one sample is at most 8 MiB and `W` is at least 18 MiB.)
fn fill() -> [usize; 3] {
    let fixed =
        2 * (FRAG_SLACK + FRAME_OVERHEAD_BYTES) + FRAME_OVERHEAD_BYTES + 12 + FRAME_OVERHEAD_BYTES;
    let sum = W - fixed;
    [sum / 3, sum / 3, sum - 2 * (sum / 3)]
}

fn push_all(h: &Hub, c: &FakeClock, lens: &[usize]) {
    for (n, l) in lens.iter().enumerate() {
        let n = u32::try_from(n).unwrap();
        at(
            h,
            c,
            u64::from(n) * 40,
            frame(true, n * 3600, *l, None, false),
        );
    }
}

/// Window cap boundary (inclusive): two fragments and the held frame fill `W` exactly and nothing is evicted;
/// one byte more and the oldest GOP goes (whole).
#[test]
fn the_window_byte_cap_is_inclusive_and_evicts_the_oldest_gop_whole_beyond_it() {
    let [a, b, c3] = fill();
    let (h, c) = hub();
    push_all(&h, &c, &[a, b, c3]);
    assert_eq!(h.retained_bytes(), W, "exactly W");
    assert_eq!(h.retained_entries(), 2, "and nothing evicted");

    let (h, c) = hub();
    push_all(&h, &c, &[a, b, c3 + 1]);
    assert_eq!(
        h.retained_entries(),
        1,
        "one byte over W: the oldest GOP goes"
    );
    assert!(h.retained_bytes() <= W);
    assert_eq!(h.epoch(), 0);
}

/// A current GOP that alone breaks `W` is an overrun, not an eviction of itself.
#[test]
fn a_current_gop_over_the_cap_is_an_overrun_that_ends_the_all_frames_cursors() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 7 * MIB, None, false));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, frame(false, 3600, 7 * MIB, None, false));
    assert_eq!(h.retained_entries(), 1);
    at(&h, &c, 80, frame(false, 7200, 7 * MIB, None, false));
    assert_eq!(h.retained_entries(), 0);
    assert!(h.retained_bytes() <= W);
    assert_eq!(h.epoch(), 0);
    assert_eq!(seen(&mut s), ["E:restarted"]);
}

/// Window entry bound: 256 fragments fit; the next one is an overrun of a GOP that has no older one to
/// make room with.
#[test]
fn the_entry_bound_is_inclusive_and_an_overrun_ends_only_the_cursors_not_the_epoch() {
    let (h, c) = hub_with(limits(|i| {
        i.window_max_entries = 256;
        i.window_min_ms = 10_000;
    }));
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    for n in 1..=256u32 {
        at(&h, &c, u64::from(n), pf(n * 3600));
    }
    assert_eq!(h.retained_entries(), 256);
    assert!(s.try_next().is_some(), "still connected at the bound");
    at(&h, &c, 300, pf(257 * 3600)); // the 257th fragment of one GOP: overrun
    assert_eq!(h.retained_entries(), 0);
    assert_eq!(h.epoch(), 0, "an overrun is not an epoch end");
    let rest = seen(&mut s);
    assert_eq!(rest.last().map(String::as_str), Some("E:restarted"));
    // Publishing resumes with the next GOP, the old subscriber stays ended, a new one reads it.
    let mut s2 = h.subscribe().unwrap();
    at(&h, &c, 310, pf(258 * 3600)); // dropped, waiting for a keyframe
    at(&h, &c, 320, key(259 * 3600));
    at(&h, &c, 330, pf(260 * 3600)); // releases the keyframe
    assert_eq!(seen(&mut s2), ["K259"], "the writer's sequence goes on");
    assert_eq!(seen(&mut s), ["E:restarted"]);
}

/// Age bound: an entry is evicted when strictly older than `window_max_age_secs` (measured from when it
/// entered the window); the current GOP older than it is an overrun, an older GOP followed by another is just
/// evicted.
#[test]
fn the_age_bound_evicts_an_old_gop_and_overruns_an_old_current_gop_exactly_at_the_boundary() {
    let l = limits(|i| {
        i.window_max_age_secs = 5;
        i.window_min_ms = 1000;
        i.source_stall_secs = 3;
    });
    // The current GOP alone: its keyframe entered the window at 2000 ms.
    for (last, overrun) in [(7000u64, false), (7001, true)] {
        let (h, c) = hub_with(l);
        at(&h, &c, 0, key(0));
        let mut s = h.subscribe().unwrap();
        for t in [2000u64, 4000, 6000, last] {
            at(&h, &c, t, pf(u32::try_from(t).unwrap() * MS));
        }
        assert_eq!(
            h.retained_entries(),
            if overrun { 0 } else { 4 },
            "at {last} ms"
        );
        assert_eq!(h.epoch(), 0);
        let end = seen(&mut s).last().cloned();
        assert_eq!(
            end.as_deref() == Some("E:restarted"),
            overrun,
            "at {last} ms"
        );
    }
    // An older GOP with a newer one after it is evicted, not an overrun: the cursor at its start is off.
    for (last, first_gop_gone) in [(7500u64, false), (7501, true)] {
        let (h, c) = hub_with(l);
        at(&h, &c, 0, key(0));
        let mut s = h.subscribe().unwrap();
        at(&h, &c, 2500, key(2500 * MS));
        at(&h, &c, 5000, pf(5000 * MS));
        at(&h, &c, last, pf(u32::try_from(last).unwrap() * MS));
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

/// The time target: the oldest GOP goes when the rest still spans `window_min_ms` before the current GOP
/// begins (`>=`), measured at each keyframe fragment.
#[test]
fn the_time_target_evicts_the_oldest_gop_exactly_when_the_rest_spans_the_target() {
    // GOPs of one frame, 4 s apart: keys at 0, 4 s, 8 s (and 12 s, which releases the 8 s one).
    for (min_ms, kept) in [(4000u32, 2usize), (4001, 3)] {
        let (h, c) = hub_with(limits(|i| i.window_min_ms = min_ms));
        for n in 0..4u32 {
            at(&h, &c, u64::from(n) * 4000, key(n * 4000 * MS));
        }
        // At the third keyframe fragment: the current GOP starts at 8 s, the second at 4 s: span 4 s.
        assert_eq!(h.retained_entries(), kept, "window_min_ms {min_ms}");
    }
}

#[test]
fn a_frame_larger_than_the_whole_window_is_dropped_as_a_loss_and_keeps_what_is_retained() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, frame(false, 7200, W, None, false)); // W + overhead > W
    assert_eq!(h.retained_entries(), 1);
    at(&h, &c, 120, pf(10_800)); // dropped: waiting for a keyframe after the loss
    at(&h, &c, 160, key(14_400));
    at(&h, &c, 200, pf(18_000));
    let got = drain(&mut s);
    assert_eq!(show(&got), ["K1", "d2", "K3"]);
    // The frame before the loss spans the gap: no tfdt jump and no hole.
    let spans: Vec<(u64, u32)> = got
        .iter()
        .filter_map(|i| match i {
            HubItem::Fragment(f) => Some((f.tfdt(), f.duration())),
            _ => None,
        })
        .collect();
    assert_eq!(spans, [(0, 3600), (3600, 10_800), (14_400, 3600)]);
}

/// #407 (a): the writer's held copy of a frame is the frame's own buffer, charged once by capacity.
#[test]
fn a_frame_is_charged_by_capacity_once_and_not_by_length() {
    let (h, c) = hub();
    let mut data = Vec::with_capacity(5000);
    data.extend_from_slice(&avcc(true, 10));
    let f = Frame::new(
        data,
        true,
        0,
        Timestamp::from_unix_millis(0),
        Some(params(1)),
        false,
    );
    at(&h, &c, 0, f);
    // Held by the writer: 5000 of capacity once (a copy would add its own), plus the parameter set.
    assert_eq!(
        h.retained_bytes(),
        5000 + FRAME_OVERHEAD_BYTES + (12 + FRAME_OVERHEAD_BYTES)
    );
}

#[test]
fn the_parameter_sets_are_charged_once_against_the_window() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let held = 100 + FRAME_OVERHEAD_BYTES;
    let ps = 5 + 7 + FRAME_OVERHEAD_BYTES;
    assert_eq!(h.retained_bytes(), held + ps);
    at(&h, &c, 40, frame(false, 3600, 100, None, false));
    let frag = 100 + FRAG_SLACK + FRAME_OVERHEAD_BYTES;
    assert_eq!(h.retained_bytes(), frag + held + ps, "once, not per frame");
}

// ---- lag rule (a): the cursor falls off the window ----

#[test]
fn a_cursor_that_falls_off_the_window_ends_lagged_exactly_when_its_entry_is_evicted() {
    let [a, b, c3] = fill();
    let start = |lens: &[usize]| {
        let (h, c) = hub();
        at(&h, &c, 0, frame(true, 0, a, None, false));
        let s = h.subscribe().unwrap();
        for (n, l) in lens.iter().enumerate() {
            let n = u32::try_from(n + 1).unwrap();
            at(
                &h,
                &c,
                u64::from(n) * 40,
                frame(true, n * 3600, *l, None, false),
            );
        }
        (h, c, s)
    };
    // The window fills exactly: the cursor's entry (ord 0) is still there.
    let (_h, _c, mut s) = start(&[b, c3]);
    assert_eq!(seen(&mut s), ["K1", "K2"]);
    // A fourth push evicts ord 0: a cursor still at ord 0 is off the window.
    let (_h, _c, mut s) = start(&[b, c3, a]);
    assert_eq!(seen(&mut s), ["E:lagged"]);
    assert_eq!(seen(&mut s), ["E:lagged"], "End repeats");
    // A cursor that already read ord 0 is at ord 1, which the fourth push leaves in place.
    let (h, c, mut s) = start(&[b, c3]);
    assert!(matches!(s.try_next(), Some(HubItem::Fragment(_))));
    at(&h, &c, 120, frame(true, 4 * 3600, a, None, false));
    assert_eq!(seen(&mut s), ["K2", "K3"]);
}

// ---- lag rule (b): persistence ----

/// 100 ms frames, 1 s GOPs and a 10 s time target (so rule (a) cannot fire first): a reader that never reads
/// trails `(i - 1) * 9000` ticks at frame `i` (the window's head is the fragment of frame `i - 1`). The
/// threshold is `max(3 s, GOP) = 3 s`.
fn lag_hub() -> (Hub, Arc<FakeClock>, Subscription) {
    let (h, c) = hub_with(limits(|i| i.window_min_ms = 10_000));
    at(&h, &c, 0, key(0));
    let s = h.subscribe().unwrap();
    (h, c, s)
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

/// The reader never reads. Frame 32 (3200 ms) is the first with a trail over 3 s, so the persistence clock
/// starts at 3200 ms and is met at exactly 6200 ms: not lagged at 6199, lagged at 6200 (each its own hub, so
/// nothing is read before the check).
#[test]
fn lag_persistence_is_met_exactly_lag_persist_secs_after_the_trail_passed_the_threshold() {
    for (check_ms, lagged) in [(6199u64, false), (6200, true)] {
        let (h, c, mut s) = lag_hub();
        for i in 1..=60 {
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

/// A trail of exactly the threshold never lags however long it lasts (8.9 s here, inside the stall bound);
/// one tick over lags after exactly the persistence. No read happens before any check.
#[test]
fn a_trail_exactly_at_the_threshold_never_lags_and_one_tick_over_lags_after_the_persistence() {
    // Frame 31 at 3100 ms releases frame 30: the head is 3.0 s from the start, equal to the threshold.
    let (h, c, mut s) = lag_hub();
    for i in 1..=31 {
        tick_frame(&h, &c, i);
    }
    c.set(12_000);
    h.tick();
    assert_ne!(last_item(&mut s).as_deref(), Some("E:lagged"));

    // One tick over, from 12 000 ms: not lagged at 14 999, lagged at 15 000.
    for (check_ms, lagged) in [(14_999u64, false), (15_000, true)] {
        let (h, c, mut s) = lag_hub();
        for i in 1..=30 {
            tick_frame(&h, &c, i);
        }
        at(&h, &c, 3100, frame(false, 30 * 9000 + 1, 100, None, false)); // 270001 ticks
        at(&h, &c, 12_000, frame(false, 31 * 9000, 100, None, false)); // releases it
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
    for (check_ms, lagged) in [(10_000u64, false), (10_500, false), (10_501, true)] {
        let (h, c) = hub_with(l);
        let frames = |from: u64, upto: u64| {
            let mut t = from;
            while t <= upto {
                let i = u32::try_from(t / 500).unwrap();
                at(&h, &c, t, frame(i % 4 == 0, i * 45_000, 100, None, false));
                t += 500;
            }
        };
        frames(0, 500);
        let mut s = h.subscribe().unwrap(); // joined at 500 ms, burst: the keyframe's fragment
        frames(1000, 10_000);
        if check_ms > 10_000 {
            c.set(check_ms);
            h.tick();
        }
        let last = last_item(&mut s);
        assert_eq!(
            last.as_deref() == Some("E:lagged"),
            lagged,
            "at {check_ms} ms: {last:?}"
        );
    }
}

#[test]
fn a_reader_that_catches_up_resets_the_persistence_clock() {
    let (h, c, mut s) = lag_hub();
    for i in 1..=40 {
        tick_frame(&h, &c, i); // over the threshold since frame 32 (3200 ms)
    }
    let _ = drain(&mut s); // caught up at 4000 ms
    tick_frame(&h, &c, 41); // trail is now 0: the clock resets
    // Not reading again.
    for i in 42..=100 {
        tick_frame(&h, &c, i);
    }
    // The trail passed 3 s again at frame 72 (7200 ms), so the lag is due at 10 200 ms. A clock that was not
    // reset at the catch-up (4100 ms) would have fired at 6200 ms.
    assert!(
        !matches!(drain(&mut s).last(), Some(HubItem::End(_))),
        "the clock was reset by the catch-up"
    );
}

#[test]
fn a_media_clock_step_that_the_cursor_catches_up_with_lags_nobody() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    for i in 1..10u32 {
        at(&h, &c, u64::from(i) * 100, pf(i * 9000));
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
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    let mut read = 0u32;
    for i in 1..40u32 {
        // 500 ms frames, a keyframe every 10 (5 s GOPs).
        at(
            &h,
            &c,
            u64::from(i) * 500,
            frame(i % 10 == 0, i * 45_000, 100, None, false),
        );
        // Keep the reader exactly 8 frames (4 s) behind the head.
        while i > 8 && read < i - 8 {
            assert!(
                matches!(s.try_next(), Some(HubItem::Fragment(_))),
                "frame {i}"
            );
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
    at(&h, &c, 0, pf(1000));
    at(&h, &c, 40, pf(4600));
    at(&h, &c, 80, key(8200));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 120, pf(11_800));
    at(&h, &c, 160, pf(15_400));
    assert_eq!(tfdts(&mut s), [0, 3600]);
    // A params delta that ends the epoch, then a keyframe: that keyframe is time 0.
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    at(&h, &c, 40, frame(false, 3600, 100, Some(params(2)), false));
    at(&h, &c, 80, bare(true, 7200, 100, None, false));
    let mut t = h.subscribe().unwrap();
    at(&h, &c, 120, bare(false, 10_800, 100, None, false));
    assert_eq!(tfdts(&mut t), [0]);
}

pub(crate) fn tfdts(s: &mut Subscription) -> Vec<u64> {
    drain(s)
        .iter()
        .filter_map(|i| match i {
            HubItem::Fragment(f) => Some(f.tfdt()),
            _ => None,
        })
        .collect()
}

/// The epoch's media clock: 0 at its first frame, counting through a loss, restarted by an epoch end.
#[test]
fn media_time_counts_through_a_loss_and_restarts_with_each_epoch() {
    let (h, c) = hub();
    at(&h, &c, 0, key(1000));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, frame(false, 4600, 100, None, true)); // loss, dropped, still counted
    at(&h, &c, 80, pf(8200)); // dropped
    at(&h, &c, 120, key(11_800));
    at(&h, &c, 160, pf(15_400));
    assert_eq!(tfdts(&mut s), [0, 10_800]);
    // A stall ends the epoch: the next epoch starts at 0 again.
    c.set(20_000);
    h.tick();
    at(&h, &c, 20_100, key(500_000));
    let mut t = h.subscribe().unwrap();
    at(&h, &c, 20_140, pf(503_600));
    at(&h, &c, 20_180, pf(507_200));
    assert_eq!(tfdts(&mut t), [0, 3600]);
}

// ---- the join burst ----

#[test]
fn a_joiner_must_drain_its_burst_within_join_burst_secs_strictly() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 500, pf(45_000));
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
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut a = h.subscribe().unwrap();
    let mut b = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    // A delta frame carrying new params: the epoch ends, the frame is dropped, the params are held.
    at(&h, &c, 80, frame(false, 7200, 100, Some(params(2)), false));
    assert_eq!(h.epoch(), 1);
    assert_eq!(h.retained_entries(), 0, "the window is cleared");
    for s in [&mut a, &mut b] {
        assert_eq!(
            seen(s),
            ["E:restarted"],
            "unread fragments are not delivered after an epoch end"
        );
    }
    at(&h, &c, 120, bare(false, 10_800, 100, None, false)); // still waiting for the keyframe
    assert_eq!(h.retained_entries(), 0);
    assert_eq!(
        h.subscribe().err(),
        Some(HubError::NotStarted),
        "no init yet"
    );
    at(&h, &c, 160, bare(true, 14_400, 100, None, false)); // the keyframe starts the epoch with the held params
    let mut d = h.subscribe().unwrap();
    at(&h, &c, 200, bare(false, 18_000, 100, None, false));
    assert_eq!(seen(&mut d), ["K1"], "a new epoch counts from 1");
    assert!(
        contains_pps(d.init(), 2),
        "the new init carries the new PPS"
    );
}

fn contains_pps(i: &wardenlens_core::live::LiveInit, tag: u8) -> bool {
    i.init_segment
        .windows(5)
        .any(|w| w == [0x68, 0xce, 0x38, 0x80, tag])
}

/// Replaces #299's "params that changed while the reader skipped arrive before its resume keyframe": under
/// ADR 0008 a reader that is behind a params change does not resume, it ends `Restarted` (MSE cannot switch
/// codec parameters mid-stream), so it can never see the new params under the old init segment.
#[test]
fn a_reader_behind_a_params_change_ends_instead_of_receiving_the_new_params() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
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
        "the three unread fragments are not delivered either"
    );
}

#[test]
fn a_keyframe_carrying_new_params_starts_the_new_epoch_at_once() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 40, frame(true, 3600, 100, Some(params(2)), false));
    assert_eq!(seen(&mut a), ["E:restarted"]);
    let mut b = h.subscribe().unwrap();
    at(&h, &c, 80, bare(false, 7200, 100, None, false));
    assert_eq!(seen(&mut b), ["K1"]);
}

#[test]
fn the_first_params_of_a_stream_are_not_a_change() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    assert_eq!(h.epoch(), 0);
}

/// #407 (b): a frame the writer rejects does not consume its parameters; the hub carries them forward to the
/// next frame it feeds. A keyframe with new parameters but a broken access unit is lost, and the next good
/// keyframe, which carries none, starts the epoch with the new ones.
#[test]
fn a_frame_the_writer_rejects_does_not_consume_its_params() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let broken = Frame::new(
        vec![0, 0, 0, 9, 0x65], // an AVCC length beyond the data
        true,
        3600,
        Timestamp::from_unix_millis(0),
        Some(params(2)),
        false,
    );
    at(&h, &c, 40, broken);
    assert_eq!(h.epoch(), 1, "the new parameters ended the epoch");
    assert_eq!(h.subscribe().err(), Some(HubError::NotStarted));
    at(&h, &c, 80, bare(true, 7200, 100, None, false));
    let s = h.subscribe().unwrap();
    assert!(
        contains_pps(s.init(), 2),
        "the init is built from the carried params"
    );
}

#[test]
fn a_source_stall_ends_the_epoch_as_source_lost_strictly_after_source_stall_secs() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut a = h.subscribe().unwrap();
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
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 10_000, pf(900_000)); // exactly the bound: no stall; a delta joins the GOP
    assert_eq!(h.epoch(), 0);
    at(&h, &c, 20_001, bare(true, 1_800_000, 100, None, false)); // 10.001 s later
    assert_eq!(h.epoch(), 1);
    assert_eq!(
        seen(&mut a).last().map(String::as_str),
        Some("E:source_lost")
    );
    // The params were not re-sent (ingest sends them once): the new epoch uses the kept ones.
    let mut b = h.subscribe().unwrap();
    at(&h, &c, 20_040, bare(false, 1_803_600, 100, None, false));
    assert_eq!(seen(&mut b), ["K1"]);
    assert!(contains_pps(b.init(), 1));
}

#[test]
fn a_subscriber_joining_during_a_stall_waits_for_the_next_epoch() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    c.set(11_000);
    h.tick(); // the stall ended the epoch
    assert_eq!(h.subscribe().err(), Some(HubError::NotStarted));
    at(&h, &c, 12_000, bare(true, 1_000_000, 100, None, false));
    let mut late = h.subscribe().unwrap();
    at(&h, &c, 12_040, bare(false, 1_003_600, 100, None, false));
    assert_eq!(
        seen(&mut late),
        ["K1"],
        "the next frame does not cut the joiner"
    );
}

/// A join after the stall bound is an event of the hub: the joiner is not served the dead epoch.
#[test]
fn a_join_after_the_stall_bound_is_not_served_the_dead_epoch() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    c.set(10_000);
    let mut ok = h.subscribe().unwrap(); // 10.000 s: still inside the bound
    assert_eq!(seen(&mut ok).len(), 0);
    c.set(10_001);
    assert_eq!(h.subscribe().err(), Some(HubError::NotStarted));
    assert_eq!(h.epoch(), 1);
    assert_eq!(seen(&mut ok), ["E:source_lost"]);
    at(&h, &c, 10_500, bare(true, 900_000, 100, None, false));
    let mut late = h.subscribe().unwrap();
    at(&h, &c, 10_540, bare(false, 903_600, 100, None, false));
    assert_eq!(seen(&mut late), ["K1"]);
}

/// A parameter set with `capacity` bytes charged in total (a real SPS in an oversized buffer).
fn spare(charge: usize) -> H264Params {
    let mut sps = Vec::with_capacity(charge - FRAME_OVERHEAD_BYTES - 5);
    sps.extend_from_slice(&[0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2]);
    H264Params::new(sps, vec![0x68, 0xce, 0x38, 0x80, 9])
}

/// `W` is a hard cap on the parameter sets too: a set whose buffer capacity is charged above `W` is rejected
/// like an oversize one (the epoch ends, nothing is stored).
#[test]
fn a_parameter_set_charged_above_w_is_rejected_and_one_exactly_at_w_is_kept() {
    // Exactly W for the set alone: kept (the keyframe no longer fits and is dropped as oversize).
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(spare(W)), false));
    assert_eq!((h.epoch(), h.retained_bytes()), (0, W));
    // One byte more: rejected, the epoch ends, nothing is stored.
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(
        &h,
        &c,
        40,
        frame(true, 3600, 100, Some(spare(W + 1)), false),
    );
    assert_eq!(h.epoch(), 1);
    assert_eq!(h.retained_bytes(), 0);
    assert_eq!(seen(&mut s), ["E:restarted"]);
}

#[test]
fn an_oversize_parameter_set_ends_the_epoch_is_not_stored_and_forgets_the_old_params() {
    for (sps, pps) in [(MAX_PARAM_SET_BYTES + 1, 2), (2, MAX_PARAM_SET_BYTES + 1)] {
        let (h, c) = hub();
        at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
        let mut a = h.subscribe().unwrap();
        let bad = H264Params::new(vec![0x67; sps], vec![0x68; pps]);
        at(&h, &c, 40, frame(true, 3600, 100, Some(bad), false));
        assert_eq!(h.epoch(), 1);
        assert_eq!(h.retained_entries(), 0, "the rejected frame is not stored");
        assert_eq!(seen(&mut a).last().map(String::as_str), Some("E:restarted"));
        // The old parameters are forgotten: a frame without any is refused (the init gate).
        at(&h, &c, 80, bare(true, 7200, 100, None, false));
        assert_eq!(h.subscribe().err(), Some(HubError::NotStarted));
        assert_eq!(h.retained_bytes(), 0);
    }
}

/// The muxer's limits are stricter than the hub's: a PPS of `MAX_PPS_LEN` bytes is accepted, one more is
/// rejected like an oversize set (the epoch ends, the params are forgotten).
#[test]
fn params_the_muxer_refuses_are_rejected_and_ones_at_its_limit_are_accepted() {
    let pps = |len: usize| {
        let mut v = vec![0x68];
        v.resize(len, 0xce);
        v
    };
    let sps = vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
    let (h, c) = hub();
    at(
        &h,
        &c,
        0,
        frame(
            true,
            0,
            100,
            Some(H264Params::new(sps.clone(), pps(1024))),
            false,
        ),
    );
    assert_eq!(h.epoch(), 0);
    assert!(h.subscribe().is_ok());
    let (h, c) = hub();
    at(
        &h,
        &c,
        0,
        frame(true, 0, 100, Some(H264Params::new(sps, pps(1025))), false),
    );
    assert_eq!(h.epoch(), 1);
    assert_eq!(h.subscribe().err(), Some(HubError::NotStarted));
    assert_eq!(h.retained_bytes(), 0);
}

// ---- loss ----

#[test]
fn a_discontinuity_on_a_delta_drops_frames_until_the_next_keyframe_and_keeps_the_epoch() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, frame(false, 7200, 100, None, true)); // loss
    at(&h, &c, 120, pf(10_800)); // dropped
    at(&h, &c, 160, key(14_400));
    at(&h, &c, 200, pf(18_000));
    assert_eq!(h.epoch(), 0);
    let got = drain(&mut s);
    assert_eq!(show(&got), ["K1", "d2", "K3"]);
    // No hole: the last fragment before the loss runs to the keyframe that ends it.
    let spans: Vec<(u64, u32)> = got
        .iter()
        .filter_map(|i| match i {
            HubItem::Fragment(f) => Some((f.tfdt(), f.duration())),
            _ => None,
        })
        .collect();
    assert_eq!(spans, [(0, 3600), (3600, 10_800), (14_400, 3600)]);
}

#[test]
fn a_joiner_during_the_lost_interval_gets_the_valid_prefix_then_the_next_keyframe() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, frame(false, 7200, 100, None, true)); // loss
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 120, key(10_800));
    at(&h, &c, 160, pf(14_400));
    assert_eq!(seen(&mut s), ["K1", "d2", "K3"]);
}

#[test]
fn a_keyframe_with_a_discontinuity_is_kept_and_the_epoch_continues() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, frame(true, 3600, 100, None, true));
    at(&h, &c, 80, pf(7200));
    assert_eq!(h.epoch(), 0);
    assert_eq!(seen(&mut s), ["K1", "K2"]);
}

/// ADR 0008 section 1: the frame held back across a loss is not flushed at close; readers drain the window.
#[test]
fn close_does_not_flush_the_frame_held_across_a_loss() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, frame(false, 7200, 100, None, true)); // loss
    h.close();
    assert_eq!(seen(&mut s), ["K1", "E:shutdown"]);
}

/// Table (TEST-9, #407 (c)): how every writer refusal is handled. A bad frame and a step the writer cannot
/// span are a loss; every other refusal ends the epoch (recovery is `end_epoch`).
#[test]
fn every_writer_refusal_is_a_loss_or_an_epoch_end() {
    use crate::window::{Reaction, react};
    use wardenlens_mp4::Mp4Error as E;
    let table: Vec<(E, Reaction)> = vec![
        (E::EmptySample, Reaction::Loss),
        (E::SampleTooLarge { len: 9, max: 8 }, Reaction::Loss),
        (E::InvalidAvcc, Reaction::Loss),
        (E::StepTooLarge { ticks: 9, max: 8 }, Reaction::Loss),
        (
            E::TimeNotIncreasing {
                previous: 2,
                dts: 1,
            },
            Reaction::EpochEnd,
        ),
        (E::SequenceExhausted, Reaction::EpochEnd),
        (E::BoxTooLarge, Reaction::EpochEnd),
        (E::NoSamples, Reaction::EpochEnd),
        (E::NoStartCode, Reaction::EpochEnd),
        (E::Io(std::io::Error::other("x")), Reaction::EpochEnd),
    ];
    for (e, want) in table {
        assert_eq!(react(&e), want, "{e}");
    }
}

/// Bad frames through the whole hub: each is a loss (the window and epoch stay, the next keyframe resumes
/// with no time jump).
#[test]
fn a_frame_the_writer_refuses_is_a_loss_and_the_next_keyframe_resumes() {
    let bad: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("truncated avcc", vec![0, 0, 0, 9, 0x41, 0xc0]),
        ("too large", {
            let mut v = avcc(false, 8 * MIB + 8);
            v.truncate(8 * MIB + 8);
            v
        }),
    ];
    for (name, data) in bad {
        let (h, c) = hub();
        at(&h, &c, 0, key(0));
        let mut s = h.subscribe().unwrap();
        at(&h, &c, 40, pf(3600));
        let f = Frame::new(
            data,
            false,
            7200,
            Timestamp::from_unix_millis(0),
            Some(params(1)),
            false,
        );
        at(&h, &c, 80, f);
        at(&h, &c, 120, pf(10_800)); // dropped: waiting for a keyframe
        at(&h, &c, 160, key(14_400));
        at(&h, &c, 200, pf(18_000));
        assert_eq!(h.epoch(), 0, "{name}");
        assert_eq!(seen(&mut s), ["K1", "d2", "K3"], "{name}");
    }
}

#[test]
fn media_time_keeps_running_through_a_loss() {
    // A frame dropped in a loss still advances the media clock: after the loss the tfdt maths see real time.
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 100, frame(false, 9000, 100, None, true)); // loss
    at(&h, &c, 200, pf(9000 * 2)); // dropped
    at(&h, &c, 300, key(9000 * 3));
    at(&h, &c, 400, pf(9000 * 4));
    let got = drain(&mut s);
    assert_eq!(show(&got), ["K1", "K2"]);
    let t: Vec<u64> = got
        .iter()
        .filter_map(|i| match i {
            HubItem::Fragment(f) => Some(f.tfdt()),
            _ => None,
        })
        .collect();
    assert_eq!(t, [0, 27_000]);
}

// ---- close and handles ----

#[test]
fn close_drains_the_window_then_ends_every_time_and_ignores_later_frames() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, pf(7200));
    h.close();
    h.publish(pf(10_800));
    assert_eq!(seen(&mut s), ["K1", "d2", "E:shutdown"]);
    assert_eq!(seen(&mut s), ["E:shutdown"]);
    assert_eq!(h.published(), 3);
}

#[test]
fn a_cloned_producer_publishes_to_the_same_subscribers() {
    let (h, _) = hub();
    let h2 = h.clone();
    h2.publish(key(0));
    let mut s = h.subscribe().unwrap();
    h2.publish(pf(3600));
    assert_eq!(seen(&mut s), ["K1"]);
}

#[test]
fn dropping_every_producer_handle_closes_the_hub_but_one_clone_keeps_it_open() {
    let (h, _) = hub();
    h.publish(key(0));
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
    h.publish(key(0));
    let handle = h.handle();
    let mut s = handle.subscribe().unwrap();
    drop(h);
    assert_eq!(seen(&mut s), ["E:source_lost"]);
    assert_eq!(handle.subscribe().err(), Some(HubError::Closed));
}

#[tokio::test]
async fn dropping_the_last_producer_wakes_a_parked_reader() {
    let (h, _) = hub();
    h.publish(key(0));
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
fn subscribers_share_one_allocation_per_fragment() {
    let (h, _) = hub();
    h.publish(key(0));
    let mut a = h.subscribe().unwrap();
    let mut b = h.subscribe().unwrap();
    h.publish(pf(3600));
    let (HubItem::Fragment(x), HubItem::Fragment(y)) =
        (a.try_next().unwrap(), b.try_next().unwrap())
    else {
        panic!("fragments");
    };
    assert!(Arc::ptr_eq(&x, &y));
    assert_eq!(x.bytes().as_ptr(), y.bytes().as_ptr(), "one buffer");
}

#[test]
fn fragments_are_stamped_with_the_injected_monotonic_clock_when_they_enter_the_window() {
    let (h, c) = hub();
    at(&h, &c, 1000, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 1234, pf(3600));
    let HubItem::Fragment(f) = s.try_next().unwrap() else {
        panic!("fragment")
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
        ScriptClock(Mutex::new(vec![50, 40, 60, 0])),
    );
    h.publish(key(0)); // reads 50
    h.publish(pf(3600)); // reads 40: stamped 50
    h.publish(pf(7200)); // reads 60
    let mut s = h.subscribe().unwrap(); // reads 0
    let stamps: Vec<u64> = drain(&mut s)
        .iter()
        .filter_map(|i| match i {
            HubItem::Fragment(f) => Some(f.at().as_millis()),
            _ => None,
        })
        .collect();
    assert_eq!(stamps, [50, 60]);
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

/// Per reader: its fragments start at a keyframe; for the all-frames readers `seq` rises by exactly one (a loss
/// is no hole: the held fragment spans it) and each `tfdt` is the previous `tfdt + duration` (no time jump);
/// a key reader's `seq` rises (a view that does not fit is not built); `End` is final. The hub stays within `W` and the entry bound after every publish.
#[test]
fn matrix_window_and_cursor_invariants_hold_for_arbitrary_interleavings() {
    let mut ended = [0u32; 3]; // lagged, restarted, other
    let mut fragments = 0u32;
    for seed in 0..12u64 {
        for entries in [256u32, 300, 1000] {
            let (h, c) = hub_with(limits(|i| {
                i.window_max_entries = entries;
                i.max_streams = 3;
            }));
            let mut rng = Lcg(seed);
            at(&h, &c, 0, key(0));
            let mut subs: Vec<Subscription> = vec![
                h.subscribe().unwrap(),
                h.subscribe().unwrap(),
                h.subscribe_mode(Mode::Keyframes).unwrap(),
            ];
            #[derive(Default, Clone)]
            struct R {
                last: Option<(u64, u64, u32)>,
                last_tag: Option<u64>,
                ended: bool,
            }
            let mut st = vec![R::default(); 3];
            let (mut n, mut ms, mut tag) = (0u32, 0u64, 0u8);
            let mut lost = std::collections::BTreeSet::new();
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
                    // The payload carries the publish index, so a delivered access unit can be traced back.
                    let (key, disc) = (k % 8 == 0, k % 15 == 1);
                    let mut data = avcc(key, len);
                    data[6..14].copy_from_slice(&u64::from(n).to_be_bytes());
                    if disc && !key {
                        lost.insert(u64::from(n));
                    }
                    let f = Frame::new(
                        data,
                        key,
                        n * 3600,
                        Timestamp::from_unix_millis(0),
                        Some(p.unwrap_or_else(|| params(1))),
                        disc,
                    );
                    at(&h, &c, ms, f);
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
                            HubItem::Fragment(f) => {
                                fragments += 1;
                                let tagged = u64::from_be_bytes(f.au()[6..14].try_into().unwrap());
                                assert!(
                                    !lost.contains(&tagged),
                                    "seed {seed}: a delta with a discontinuity was delivered"
                                );
                                // A loss between the previous fragment and this one: this one is a keyframe.
                                if let Some(prev) = r.last_tag
                                    && lost.range(prev + 1..tagged).next().is_some()
                                {
                                    assert!(f.is_sync(), "seed {seed}: a delta follows a loss");
                                }
                                r.last_tag = Some(tagged);
                                match r.last {
                                    Some((seq, tfdt, dur)) => {
                                        if i < 2 {
                                            assert_eq!(
                                                f.seq(),
                                                seq + 1,
                                                "seed {seed}: no hole in seq"
                                            );
                                            assert_eq!(
                                                f.tfdt(),
                                                tfdt + u64::from(dur),
                                                "no time jump"
                                            );
                                        } else {
                                            // A key view that did not fit is not built: a hole in its seq.
                                            assert!(f.seq() > seq && f.is_sync(), "key view");
                                        }
                                    }
                                    None => assert!(f.is_sync(), "starts at a keyframe"),
                                }
                                r.last = Some((f.seq(), f.tfdt(), f.duration()));
                            }
                            HubItem::End(e) => {
                                let slot = match e {
                                    LiveEndReason::Lagged => 0,
                                    LiveEndReason::Restarted => 1,
                                    _ => 2,
                                };
                                if let Some(x) = ended.get_mut(slot) {
                                    *x += 1;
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
    assert!(fragments > 0);
    assert!(ended[0] > 0, "the matrix reached the lag path");
    assert!(ended[1] > 0, "the matrix reached the restart path");
}
