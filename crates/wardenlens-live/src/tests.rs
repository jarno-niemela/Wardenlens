//! Tests with a fake source and a fake clock: no sleeps, no real time, no network (TEST-5). Waiting is on
//! conditions (`next().await` completing), never on time.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};

use crate::{
    HubError, HubItem, LimitsError, LiveHub, LiveLimits, MAX_PARAM_SET_BYTES, Subscription,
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
/// The smallest legal `queue_bytes` (ADR 0008 section 1: 18 MiB).
const Q: usize = 18 * MIB;

fn params(tag: u8) -> H264Params {
    H264Params::new(vec![0x67, tag], vec![0x68, tag])
}

fn frame(key: bool, ts: u32, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(
        vec![0u8; len],
        key,
        ts,
        Timestamp::from_unix_millis(0),
        p,
        disc,
    )
}

fn key(ts: u32) -> Frame {
    frame(true, ts, 100, None, false)
}

fn pf(ts: u32) -> Frame {
    frame(false, ts, 100, None, false)
}

fn hub_with(
    max_subs: usize,
    frames: usize,
    bytes: usize,
) -> (LiveHub<SharedClock>, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::default());
    let limits = LiveLimits::new(max_subs, frames, bytes).unwrap();
    let cam = CameraId::new("cam-a").unwrap();
    (
        LiveHub::new(
            cam,
            StreamRole::Sub,
            limits,
            SharedClock(Arc::clone(&clock)),
        ),
        clock,
    )
}

fn hub() -> (LiveHub<SharedClock>, Arc<FakeClock>) {
    hub_with(4, 8, Q)
}

fn drain(sub: &mut Subscription) -> Vec<HubItem> {
    // `End` repeats forever, so it ends the drain.
    let mut out = Vec::new();
    while let Some(item) = sub.try_next() {
        let end = matches!(item, HubItem::End);
        out.push(item);
        if end {
            break;
        }
    }
    out
}

/// A compact view of an item: `P<tag>` params (the second SPS byte), `S<n>` skipped, `K<seq>`/`d<seq>` key/delta frame, `E` end.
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
            HubItem::End => "E".to_owned(),
        })
        .collect()
}

// ---- limits: one test per error variant, and the edges ----

#[test]
fn limits_refuse_each_out_of_range_field_with_its_own_variant() {
    assert_eq!(LiveLimits::new(0, 8, Q), Err(LimitsError::Subscribers(0)));
    assert_eq!(LiveLimits::new(65, 8, Q), Err(LimitsError::Subscribers(65)));
    assert_eq!(LiveLimits::new(1, 3, Q), Err(LimitsError::QueueFrames(3)));
    assert_eq!(
        LiveLimits::new(1, 4097, Q),
        Err(LimitsError::QueueFrames(4097))
    );
    assert_eq!(
        LiveLimits::new(1, 4, Q - 1),
        Err(LimitsError::QueueBytes(Q - 1))
    );
    assert_eq!(
        LiveLimits::new(1, 4, MIB),
        Err(LimitsError::QueueBytes(MIB))
    );
    let too_big = 128 * MIB + 1;
    assert_eq!(
        LiveLimits::new(1, 4, too_big),
        Err(LimitsError::QueueBytes(too_big))
    );
    // The edges themselves are accepted (ADR 0008: 18-128 MiB, 1-64 streams).
    assert!(LiveLimits::new(1, 4, Q).is_ok());
    assert!(LiveLimits::new(64, 4096, 128 * MIB).is_ok());
    assert!(LiveLimits::default().queue_frames() >= LiveLimits::MIN_QUEUE_FRAMES);
    assert!(LimitsError::Subscribers(0).to_string().contains('0'));
}

// ---- subscriber cap ----

#[test]
fn subscribing_beyond_the_cap_is_refused_and_a_dropped_subscriber_frees_its_slot() {
    let (h, _) = hub_with(2, 8, Q);
    let a = h.subscribe().unwrap();
    let _b = h.subscribe().unwrap();
    assert_eq!(h.subscriber_count(), 2);
    assert!(matches!(
        h.subscribe(),
        Err(HubError::TooManySubscribers { max: 2 })
    ));
    assert_eq!(h.subscriber_count(), 2, "a refusal takes no slot");
    drop(a);
    assert_eq!(h.subscriber_count(), 1);
    assert!(h.subscribe().is_ok());
}

#[test]
fn subscribing_to_a_closed_hub_is_refused_with_closed() {
    let (h, _) = hub();
    h.close();
    assert!(matches!(h.subscribe(), Err(HubError::Closed)));
    assert!(HubError::Closed.to_string().contains("closed"));
    assert!(
        HubError::TooManySubscribers { max: 7 }
            .to_string()
            .contains('7')
    );
}

// ---- join: cached params and keyframe first ----

#[test]
fn a_new_subscriber_gets_params_then_the_cached_gop_from_its_keyframe() {
    let (h, _) = hub();
    h.publish(frame(true, 0, 100, Some(params(1)), false)); // seq 1
    h.publish(pf(3600)); // 2
    h.publish(pf(7200)); // 3
    h.publish(key(10_800)); // 4: a new GOP, the old one is no longer needed
    h.publish(pf(14_400)); // 5
    let mut s = h.subscribe().unwrap();
    assert_eq!(show(&drain(&mut s)), ["P1", "K4", "d5"]);
    // Live frames follow in order.
    h.publish(pf(18_000));
    assert_eq!(show(&drain(&mut s)), ["d6"]);
}

#[test]
fn a_subscriber_that_joins_before_any_keyframe_waits_and_starts_at_the_next_one() {
    let (h, _) = hub();
    h.publish(pf(0)); // a delta frame first: nothing decodable is cached
    let mut s = h.subscribe().unwrap();
    assert!(drain(&mut s).is_empty());
    h.publish(pf(3600));
    assert!(drain(&mut s).is_empty(), "delta frames are not delivered");
    h.publish(frame(true, 7200, 100, Some(params(1)), false)); // seq 3
    assert_eq!(show(&drain(&mut s)), ["P1", "K3"]);
    assert_eq!(
        s.skipped_total(),
        0,
        "frames before the join are not a skip"
    );
}

#[test]
fn a_gop_over_its_cap_is_not_cached_and_the_joiner_waits_for_the_next_keyframe() {
    // gop cap = half of 4 frames = 2 entries.
    let (h, _) = hub_with(2, 4, Q);
    h.publish(key(0));
    h.publish(pf(1));
    h.publish(pf(2)); // third frame of the GOP: over the cap of 2
    let mut s = h.subscribe().unwrap();
    assert!(drain(&mut s).is_empty());
    h.publish(key(3)); // seq 4
    assert_eq!(show(&drain(&mut s)), ["K4"]);
}

#[test]
fn a_gop_over_its_byte_cap_is_not_cached() {
    // gop byte cap = Q / 2 = 9 MiB; one 10 MiB keyframe exceeds it.
    let (h, _) = hub_with(2, 8, Q);
    h.publish(frame(true, 0, 10 * MIB, None, false));
    let mut s = h.subscribe().unwrap();
    assert!(drain(&mut s).is_empty());
}

#[test]
fn a_discontinuity_inside_a_gop_makes_the_cached_gop_undecodable() {
    let (h, _) = hub();
    h.publish(key(0));
    h.publish(frame(false, 1, 100, None, true)); // frames were lost before this one
    let mut s = h.subscribe().unwrap();
    assert!(drain(&mut s).is_empty(), "a gap in the GOP is not served");
    h.publish(frame(true, 2, 100, None, true)); // a keyframe with a discontinuity restarts cleanly
    h.publish(pf(3));
    let mut late = h.subscribe().unwrap();
    assert_eq!(show(&drain(&mut late)), ["K3", "d4"]);
}

// ---- slow subscriber never delays the producer or a fast one ----

#[test]
fn a_subscriber_that_never_reads_does_not_stop_the_producer_or_a_fast_subscriber() {
    let (h, _) = hub_with(4, 4, Q);
    let mut fast = h.subscribe().unwrap();
    let slow = h.subscribe().unwrap();
    let mut seen = Vec::new();
    for i in 0..200u32 {
        // One keyframe every 10 frames.
        h.publish(frame(i % 10 == 0, i, 100, None, false));
        seen.extend(drain(&mut fast));
        assert!(slow.queued() <= 4 + 2, "the slow queue stays bounded");
    }
    assert_eq!(
        h.published(),
        200,
        "the producer advanced through every call"
    );
    let frames: Vec<u64> = seen
        .iter()
        .filter_map(|i| match i {
            HubItem::Frame(f) => Some(f.seq()),
            _ => None,
        })
        .collect();
    assert_eq!(
        frames,
        (1..=200).collect::<Vec<_>>(),
        "the fast reader lost nothing"
    );
    assert!(slow.skipped_total() > 0, "the slow reader was moved on");
}

#[tokio::test]
async fn a_parked_reader_gets_params_then_the_frame_and_the_close_does_not_lose_the_queue() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    let task = tokio::spawn(async move {
        let first = s.next().await;
        let second = s.next().await;
        (first, second)
    });
    tokio::task::yield_now().await; // let the reader park (no timing assumed: a missed wake-up would hang)
    h.publish(frame(true, 0, 100, Some(params(1)), false));
    tokio::task::yield_now().await;
    h.close();
    let (first, second) = task.await.unwrap();
    assert!(matches!(first, HubItem::Params(_)));
    // The keyframe is still queued behind the params, so the second item is the frame, not End.
    assert!(matches!(second, HubItem::Frame(_)));
}

#[tokio::test]
async fn a_publish_before_the_reader_parks_is_not_lost() {
    // Notify stores one permit: the wake-up cannot be missed.
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    h.publish(key(0));
    assert!(matches!(s.next().await, HubItem::Frame(_)));
}

// ---- lag: resume at the next keyframe, told via the counter ----

#[test]
fn a_lagging_subscriber_resumes_at_the_next_keyframe_and_is_told_what_it_skipped() {
    let (h, _) = hub_with(2, 4, Q);
    let mut s = h.subscribe().unwrap(); // waiting
    h.publish(frame(true, 0, 100, Some(params(1)), false)); // seq1: P, K1 queued (2 entries)
    // The reader does not read. Frames 2,3 fill the queue (4 entries); frame 4 overflows.
    h.publish(pf(1)); // 2
    h.publish(pf(2)); // 3
    h.publish(pf(3)); // 4: queue full, so the queue is dropped
    h.publish(pf(4)); // 5: dropped while waiting for a keyframe
    assert_eq!(
        s.skipped_total(),
        5,
        "frames 1 to 5 were lost to this reader"
    );
    assert_eq!(s.queued(), 0, "the queue was dropped");
    h.publish(key(5)); // 6: the resume point
    h.publish(pf(6)); // 7
    let got = show(&drain(&mut s));
    // Params are sent again after a skip, because the queued copy was dropped.
    assert_eq!(got, ["S5", "P1", "K6", "d7"]);
    assert_eq!(s.skipped_total(), 5);
}

#[test]
fn an_overflow_on_a_keyframe_resumes_at_that_keyframe() {
    let (h, _) = hub_with(2, 4, Q);
    let mut s = h.subscribe().unwrap();
    h.publish(frame(true, 0, 100, Some(params(1)), false)); // 1
    h.publish(pf(1)); // 2
    h.publish(pf(2)); // 3: queue is P,K1,d2,d3 = 4 entries
    h.publish(key(3)); // 4: overflows; it is a keyframe, so it is where the reader resumes
    assert_eq!(show(&drain(&mut s)), ["S3", "P1", "K4"]);
    assert_eq!(s.skipped_total(), 3);
}

#[test]
fn lag_is_counted_in_bytes_not_only_in_frames() {
    // 18 MiB of queue; each frame is charged 8 MiB + 256: the third does not fit.
    let (h, _) = hub_with(2, 64, Q);
    let mut s = h.subscribe().unwrap();
    h.publish(frame(true, 0, 8 * MIB, None, false)); // 1
    h.publish(frame(false, 1, 8 * MIB, None, false)); // 2: 16 MiB + overhead
    h.publish(frame(false, 2, 8 * MIB, None, false)); // 3: over 18 MiB
    assert_eq!(s.queued(), 0);
    assert_eq!(s.skipped_total(), 3);
    h.publish(frame(true, 3, 100, None, false)); // 4
    assert_eq!(show(&drain(&mut s)), ["S3", "K4"]);
}

#[test]
fn a_frame_larger_than_the_whole_queue_is_skipped_not_stored() {
    let (h, _) = hub_with(2, 8, Q);
    let mut s = h.subscribe().unwrap();
    h.publish(frame(true, 0, Q, None, false)); // charge Q + 256: can never fit
    assert_eq!(s.queued(), 0);
    assert_eq!(s.skipped_total(), 1);
    h.publish(key(1)); // 2
    assert_eq!(show(&drain(&mut s)), ["S1", "K2"]);
}

#[test]
fn a_discontinuity_on_a_delta_frame_sends_the_reader_to_the_next_keyframe() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    h.publish(key(0)); // 1
    h.publish(pf(1)); // 2
    h.publish(frame(false, 2, 100, None, true)); // 3: lost frames before it
    h.publish(pf(3)); // 4
    h.publish(key(4)); // 5
    // Frames 1 and 2 were already queued and are still delivered; 3 and 4 are skipped.
    assert_eq!(show(&drain(&mut s)), ["K1", "d2", "S2", "K5"]);
}

#[test]
fn a_reader_that_lags_twice_accumulates_the_counter() {
    let (h, _) = hub_with(2, 4, Q);
    let mut s = h.subscribe().unwrap();
    for round in 0..2u32 {
        for i in 0..4 {
            h.publish(frame(i == 0, round * 10 + i, 100, None, false));
        }
        h.publish(pf(99)); // overflow
        let _ = drain(&mut s);
    }
    assert_eq!(s.skipped_total(), 10);
}

#[test]
fn params_that_changed_while_the_reader_skipped_arrive_before_its_resume_keyframe() {
    let (h, _) = hub_with(2, 4, Q);
    let mut s = h.subscribe().unwrap();
    h.publish(frame(true, 0, 100, Some(params(1)), false));
    let _ = drain(&mut s); // P(1), K1 delivered
    for t in 1..=4 {
        h.publish(pf(t)); // 2..5: overflows at 5th entry? queue holds up to 4 entries
    }
    h.publish(frame(true, 9, 100, Some(params(2)), false));
    let items = drain(&mut s);
    let HubItem::Params(p) = items.get(1).unwrap() else {
        panic!("expected the new params second, got {:?}", show(&items));
    };
    assert_eq!(p.sps, vec![0x67, 2]);
}

// ---- sharing, clock, bounds on parameters ----

#[test]
fn subscribers_share_one_allocation_per_frame() {
    let (h, _) = hub();
    let mut a = h.subscribe().unwrap();
    let mut b = h.subscribe().unwrap();
    h.publish(key(0));
    let (HubItem::Frame(fa), HubItem::Frame(fb)) = (a.try_next().unwrap(), b.try_next().unwrap())
    else {
        panic!("expected frames");
    };
    assert!(Arc::ptr_eq(&fa, &fb));
}

#[test]
fn frames_are_stamped_with_the_injected_monotonic_clock() {
    let (h, clock) = hub();
    let mut s = h.subscribe().unwrap();
    clock.set(1234);
    h.publish(key(0));
    let Some(HubItem::Frame(f)) = s.try_next() else {
        panic!("expected a frame");
    };
    assert_eq!(f.at(), MonoMs::from_millis(1234));
    assert_eq!(f.seq(), 1);
}

#[test]
fn oversize_parameter_sets_are_not_cached() {
    let (h, _) = hub();
    let big = H264Params::new(vec![0; MAX_PARAM_SET_BYTES + 1], vec![0x68]);
    h.publish(frame(true, 0, 100, Some(big), false));
    let mut s = h.subscribe().unwrap();
    // The keyframe is served, but no params are invented.
    assert_eq!(show(&drain(&mut s)), ["K1"]);
    // A set exactly at the bound is cached.
    let ok = H264Params::new(vec![0; MAX_PARAM_SET_BYTES], vec![0; MAX_PARAM_SET_BYTES]);
    h.publish(frame(true, 1, 100, Some(ok), false));
    let mut s2 = h.subscribe().unwrap();
    assert_eq!(show(&drain(&mut s2)), ["P0", "K2"]);
}

#[test]
fn an_unchanged_params_frame_does_not_resend_params() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    h.publish(frame(true, 0, 100, Some(params(1)), false));
    h.publish(frame(false, 1, 100, Some(params(1)), false));
    assert_eq!(show(&drain(&mut s)), ["P1", "K1", "d2"]);
}

// ---- close ----

#[test]
fn close_drains_the_queue_then_ends_every_time_and_ignores_later_frames() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    h.publish(key(0));
    h.close();
    h.publish(key(1)); // ignored
    assert_eq!(h.published(), 1);
    assert_eq!(show(&drain(&mut s)), ["K1", "E"]);
    assert!(matches!(s.try_next(), Some(HubItem::End)));
    assert!(matches!(s.try_next(), Some(HubItem::End)));
}

// ---- clones share one hub ----

#[test]
fn a_cloned_handle_publishes_to_the_same_subscribers() {
    let (h, _) = hub();
    let h2 = h.clone();
    let mut s = h.subscribe().unwrap();
    h2.publish(key(0));
    assert_eq!(show(&drain(&mut s)), ["K1"]);
    assert_eq!(h2.camera().as_str(), "cam-a");
    assert_eq!(h2.role(), StreamRole::Sub);
    assert_eq!(h2.limits().queue_frames(), 8);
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

#[test]
fn matrix_every_delivered_gap_is_reported_and_every_resume_is_a_keyframe() {
    for seed in 0..40u64 {
        for (frames, bytes) in [(4usize, Q), (6, Q), (16, Q)] {
            let (h, _) = hub_with(3, frames, bytes);
            let mut rng = Lcg(seed);
            let mut subs: Vec<Subscription> = (0..2).map(|_| h.subscribe().unwrap()).collect();
            // Per subscriber: the last delivered seq, and skips reported since.
            let mut last: Vec<Option<u64>> = vec![None; 2];
            let mut reported: Vec<u64> = vec![0; 2];
            // The tag of the last `Params` each reader got; the tag counter; the seq of the first params.
            let mut cur_tag: Vec<Option<u8>> = vec![None; 2];
            let mut tag = 0u8;
            let mut first_params_seq: Option<u64> = None;
            let mut published = 0u64;
            for _ in 0..600 {
                let r = rng.next();
                // Publish a burst of 1-5 frames (a keyframe 1 in 6, a big frame 1 in 25, a gap 1 in 20).
                for _ in 0..=(r % 5) {
                    let k = rng.next();
                    let len = if k.is_multiple_of(25) { 8 * MIB } else { 100 };
                    // One frame in four carries new parameters (every tag differs from the previous one).
                    let p = (k % 4 == 3).then(|| {
                        tag = tag.wrapping_add(1);
                        params(tag)
                    });
                    published += 1;
                    if p.is_some() && first_params_seq.is_none() {
                        first_params_seq = Some(published);
                    }
                    h.publish(frame(k.is_multiple_of(6), 0, len, p, k % 20 == 1));
                }
                // Each subscriber reads a random number of items (some read none: a slow reader).
                for (i, s) in subs.iter_mut().enumerate() {
                    let take = if i == 0 { rng.next() % 12 } else { 100 };
                    for _ in 0..take {
                        let Some(item) = s.try_next() else { break };
                        match item {
                            HubItem::Skipped { frames } => {
                                reported[i] += frames;
                            }
                            HubItem::Frame(f) => {
                                let seq = f.seq();
                                // `Params` precede the first frame that uses them.
                                if let Some(p) = &f.frame().params {
                                    assert_eq!(cur_tag[i], p.sps.get(1).copied(), "params order");
                                }
                                if first_params_seq.is_some_and(|q| seq >= q) {
                                    assert!(cur_tag[i].is_some(), "params before the first frame");
                                }
                                if let Some(prev) = last[i] {
                                    assert!(seq > prev, "order");
                                    let gap = seq - prev - 1;
                                    // The first delivered frame after a gap is a keyframe and the gap is reported
                                    // exactly, except gaps made of frames the producer's own discontinuity
                                    // dropped before they were counted (none: every published frame is counted).
                                    assert_eq!(
                                        reported[i], gap,
                                        "seed {seed}: gap {gap} vs reported"
                                    );
                                    if gap > 0 {
                                        assert!(f.frame().is_keyframe, "resume at a keyframe");
                                    }
                                } else {
                                    assert!(f.frame().is_keyframe, "first frame is a keyframe");
                                }
                                reported[i] = 0;
                                last[i] = Some(seq);
                            }
                            HubItem::Params(p) => cur_tag[i] = p.sps.get(1).copied(),
                            HubItem::End => panic!("End on an open hub"),
                        }
                    }
                    assert!(s.queued() <= frames + 2, "queue bound");
                }
            }
            assert_eq!(h.published(), published);
        }
    }
}

#[tokio::test]
async fn close_wakes_a_reader_parked_on_an_empty_queue() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    let task = tokio::spawn(async move { s.next().await });
    tokio::task::yield_now().await;
    h.close();
    assert!(matches!(task.await.unwrap(), HubItem::End));
}

#[tokio::test]
async fn publish_alone_wakes_a_reader_parked_on_an_empty_queue() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    let task = tokio::spawn(async move { s.next().await });
    tokio::task::yield_now().await;
    h.publish(key(0)); // no close: only the publish can wake it
    assert!(matches!(task.await.unwrap(), HubItem::Frame(_)));
}

#[test]
fn the_byte_cap_is_inclusive_at_the_queue_and_at_the_gop_cache() {
    // Queue: exactly queue_bytes fits (charge = len + 256 = Q), one byte more does not.
    let (h, _) = hub_with(2, 8, Q);
    let s = h.subscribe().unwrap();
    h.publish(frame(true, 0, Q - 256, None, false));
    assert_eq!(s.queued(), 1, "exactly the cap fits");
    assert_eq!(s.skipped_total(), 0);
    let (h2, _) = hub_with(2, 8, Q);
    let s2 = h2.subscribe().unwrap();
    h2.publish(frame(true, 0, Q - 255, None, false));
    assert_eq!(s2.queued(), 0, "one byte over does not");
    // GOP cache: exactly half the queue bytes is cached, one more is not.
    let (h3, _) = hub_with(2, 8, Q);
    h3.publish(frame(true, 0, Q / 2 - 256, None, false));
    let mut j = h3.subscribe().unwrap();
    assert_eq!(show(&drain(&mut j)), ["K1"]);
    let (h4, _) = hub_with(2, 8, Q);
    h4.publish(frame(true, 0, Q / 2 - 255, None, false));
    let mut j4 = h4.subscribe().unwrap();
    assert!(drain(&mut j4).is_empty());
}

#[test]
fn reading_frees_queue_bytes() {
    let (h, _) = hub_with(2, 8, Q);
    let mut s = h.subscribe().unwrap();
    for i in 0..10u32 {
        h.publish(frame(i == 0, i, 8 * MIB, None, false));
        assert!(matches!(s.try_next(), Some(HubItem::Frame(_))));
    }
    assert_eq!(
        s.skipped_total(),
        0,
        "a reader that keeps up is never skipped"
    );
}

#[test]
fn identical_params_after_a_discontinuity_are_not_resent_for_a_live_or_a_joined_reader() {
    for joined_late in [false, true] {
        let (h, _) = hub();
        let mut live = if joined_late {
            None
        } else {
            Some(h.subscribe().unwrap())
        };
        h.publish(frame(true, 0, 100, Some(params(1)), false)); // 1
        let mut s = live.take().unwrap_or_else(|| h.subscribe().unwrap());
        let _ = drain(&mut s);
        h.publish(frame(false, 1, 100, Some(params(1)), true)); // 2: a gap, same params
        h.publish(key(2)); // 3
        assert_eq!(
            show(&drain(&mut s)),
            ["S1", "K3"],
            "joined_late={joined_late}"
        );
    }
}

#[test]
fn an_oversize_pps_alone_is_not_cached() {
    let (h, _) = hub();
    let bad = H264Params::new(vec![0x67], vec![0; MAX_PARAM_SET_BYTES + 1]);
    h.publish(frame(true, 0, 100, Some(bad), false));
    let mut s = h.subscribe().unwrap();
    assert_eq!(show(&drain(&mut s)), ["K1"]);
}

// ---- round 2 ----

#[test]
fn a_params_change_reaches_a_reader_that_is_keeping_up_before_the_frame_that_uses_it() {
    let (h, _) = hub();
    let mut live = h.subscribe().unwrap();
    h.publish(frame(true, 0, 100, Some(params(1)), false)); // 1
    assert_eq!(show(&drain(&mut live)), ["P1", "K1"]);
    h.publish(frame(false, 1, 100, Some(params(2)), false)); // 2: a delta that changes them
    assert_eq!(show(&drain(&mut live)), ["P2", "d2"]);
    h.publish(frame(true, 2, 100, Some(params(3)), false)); // 3: a keyframe that changes them
    assert_eq!(show(&drain(&mut live)), ["P3", "K3"]);
    // A joiner sees the same order, from the cached GOP.
    let mut joiner = h.subscribe().unwrap();
    assert_eq!(show(&drain(&mut joiner)), ["P3", "K3"]);
}

#[test]
fn a_gop_joiner_gets_the_params_of_its_keyframe_then_the_change_before_the_frame_that_made_it() {
    let (h, _) = hub();
    h.publish(frame(true, 0, 100, Some(params(1)), false)); // 1
    h.publish(frame(false, 1, 100, Some(params(2)), false)); // 2
    h.publish(pf(2)); // 3
    let mut joiner = h.subscribe().unwrap();
    assert_eq!(show(&drain(&mut joiner)), ["P1", "K1", "P2", "d2", "d3"]);
    // Nothing is repeated afterwards.
    h.publish(pf(3));
    assert_eq!(show(&drain(&mut joiner)), ["d4"]);
}

#[test]
fn dropping_every_handle_closes_the_hub_but_one_clone_keeps_it_open() {
    let (h, _) = hub();
    let h2 = h.clone();
    let mut s = h.subscribe().unwrap();
    h.publish(key(0));
    drop(h);
    assert_eq!(show(&drain(&mut s)), ["K1"], "one handle left: still open");
    h2.publish(key(1));
    assert_eq!(show(&drain(&mut s)), ["K2"]);
    drop(h2);
    assert_eq!(show(&drain(&mut s)), ["E"]);
}

#[tokio::test]
async fn dropping_the_last_handle_wakes_a_parked_reader() {
    let (h, _) = hub();
    let mut s = h.subscribe().unwrap();
    let task = tokio::spawn(async move { s.next().await });
    tokio::task::yield_now().await;
    drop(h);
    assert!(matches!(task.await.unwrap(), HubItem::End));
}

#[test]
fn a_frame_is_charged_for_its_parameter_sets() {
    let ps = H264Params::new(vec![0; 100], vec![0; 100]);
    assert_eq!(
        crate::hub::charge(&frame(true, 0, 1000, Some(ps), false)),
        1000 + 200 + crate::FRAME_OVERHEAD_BYTES
    );
    assert_eq!(
        crate::hub::charge(&frame(true, 0, 1000, None, false)),
        1000 + crate::FRAME_OVERHEAD_BYTES
    );
    // At the queue: data + params + 256 == Q fits; one more byte does not.
    let fit = H264Params::new(vec![0; 100], vec![0; 100]);
    let (h, _) = hub_with(2, 8, Q);
    let s = h.subscribe().unwrap();
    h.publish(frame(true, 0, Q - 256 - 200, Some(fit.clone()), false));
    assert_eq!(s.queued(), 2, "params + frame at exactly the cap");
    let (h2, _) = hub_with(2, 8, Q);
    let s2 = h2.subscribe().unwrap();
    h2.publish(frame(true, 0, Q - 256 - 199, Some(fit), false));
    assert_eq!(s2.queued(), 0, "one byte over");
}

#[test]
fn a_rejected_oversize_param_set_clears_the_cached_params_and_is_not_stored() {
    let (h, _) = hub();
    h.publish(frame(true, 0, 100, Some(params(1)), false)); // 1
    let bad = H264Params::new(vec![0x67, 9], vec![0; MAX_PARAM_SET_BYTES + 1]);
    h.publish(frame(true, 1, 100, Some(bad), false)); // 2
    let mut joiner = h.subscribe().unwrap();
    // The old params describe a different stream: none are served, and the bad set is not kept on the frame.
    let items = drain(&mut joiner);
    assert_eq!(show(&items), ["K2"]);
    let Some(HubItem::Frame(f)) = items.first() else {
        panic!("expected the frame");
    };
    assert!(f.frame().params.is_none());
    // A good set afterwards is served again.
    h.publish(frame(true, 2, 100, Some(params(3)), false)); // 3
    let mut j2 = h.subscribe().unwrap();
    assert_eq!(show(&drain(&mut j2)), ["P3", "K3"]);
    // A rejected set on a delta makes the cached GOP unusable until the next keyframe.
    let (h2, _) = hub();
    h2.publish(frame(true, 0, 100, Some(params(1)), false));
    let bad2 = H264Params::new(vec![0; MAX_PARAM_SET_BYTES + 1], vec![0x68]);
    h2.publish(frame(false, 1, 100, Some(bad2), false));
    let mut j3 = h2.subscribe().unwrap();
    assert!(drain(&mut j3).is_empty());
}

#[test]
fn an_undeliverable_keyframe_before_the_first_one_counts_the_wait_consistently() {
    let (h, _) = hub_with(2, 8, Q);
    let mut s = h.subscribe().unwrap();
    h.publish(frame(true, 0, Q, None, false)); // 1: charge over the cap
    h.publish(pf(1)); // 2: now counted, like after any skip
    h.publish(pf(2)); // 3
    h.publish(key(3)); // 4
    assert_eq!(show(&drain(&mut s)), ["S3", "K4"]);
    assert_eq!(s.skipped_total(), 3);
}

#[test]
fn an_undeliverable_frame_keeps_what_is_already_queued() {
    let (h, _) = hub_with(2, 8, Q);
    let mut s = h.subscribe().unwrap();
    h.publish(key(0)); // 1
    h.publish(pf(1)); // 2
    h.publish(frame(false, 2, Q, None, false)); // 3: can never fit
    assert_eq!(s.queued(), 2, "the decodable prefix survives");
    h.publish(pf(3)); // 4: undecodable, skipped
    h.publish(key(4)); // 5
    assert_eq!(show(&drain(&mut s)), ["K1", "d2", "S2", "K5"]);
}

/// A clock that replays a script, so a later reading can be earlier than a previous one.
struct ScriptClock(std::sync::Mutex<std::collections::VecDeque<u64>>);

impl MonotonicClock for ScriptClock {
    fn now(&self) -> MonoMs {
        let v = self.0.lock().unwrap().pop_front().unwrap_or(0);
        MonoMs::from_millis(v)
    }
}

#[test]
fn a_later_seq_that_read_an_earlier_clock_value_gets_the_last_stamp() {
    let limits = LiveLimits::new(2, 8, Q).unwrap();
    let clock = ScriptClock(std::sync::Mutex::new([10, 5, 20, 19].into()));
    let h = LiveHub::new(
        CameraId::new("cam-a").unwrap(),
        StreamRole::Sub,
        limits,
        clock,
    );
    let mut s = h.subscribe().unwrap();
    for i in 0..4 {
        h.publish(frame(i == 0, i, 100, None, false));
    }
    let stamps: Vec<u64> = std::iter::from_fn(|| s.try_next())
        .filter_map(|i| match i {
            HubItem::Frame(f) => Some(f.at().as_millis()),
            _ => None,
        })
        .collect();
    assert_eq!(stamps, [10, 10, 20, 20]);
}
