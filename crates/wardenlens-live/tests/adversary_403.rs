//! Adversary tests for the shared live window (PR #415, ticket #403, ADR 0008 section 1). Public API only;
//! the injected clock only (TEST-5). The only real time is a generous hang guard (`recv_timeout`).

#![expect(
    clippy::unwrap_used,
    clippy::many_single_char_names,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::manual_is_multiple_of,
    reason = "an integration test: unwrap and plain arithmetic are the assertions"
)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{HubItem, LiveEndReason, LiveHub, LiveLimits, LiveLimitsInput, Subscription};

const MIB: usize = 1024 * 1024;
const W: usize = 18 * MIB;

#[derive(Default)]
struct Fake(AtomicU64);

struct Shared(Arc<Fake>);

impl MonotonicClock for Shared {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.0.load(Ordering::SeqCst))
    }
}

fn limits(f: impl FnOnce(&mut LiveLimitsInput)) -> LiveLimits {
    let mut i = LiveLimitsInput {
        window_bytes: W as u64,
        ..LiveLimitsInput::default()
    };
    f(&mut i);
    i.max_streams_per_principal = i.max_streams_per_principal.min(i.max_streams);
    i.remote_streams = i.remote_streams.min(i.max_streams);
    i.remote_streams_per_principal = i.remote_streams_per_principal.min(i.remote_streams);
    LiveLimits::new(i).unwrap()
}

type Hub = LiveHub<Shared>;

fn hub_with(l: LiveLimits) -> (Hub, Arc<Fake>) {
    let c = Arc::new(Fake::default());
    (
        LiveHub::new(
            CameraId::new("cam-adv403").unwrap(),
            StreamRole::Main,
            l,
            Shared(Arc::clone(&c)),
        ),
        c,
    )
}

fn hub() -> (Hub, Arc<Fake>) {
    hub_with(limits(|_| {}))
}

/// Valid parameter sets (a real SPS); the tag distinguishes them by the last PPS byte.
fn params(tag: u8) -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80, tag],
    )
}

/// An AVCC access unit of `len` bytes (one IDR or P slice NAL unit).
fn avcc(key: bool, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    if len >= 6 {
        v.extend_from_slice(&u32::try_from(len.saturating_sub(4)).unwrap().to_be_bytes());
        v.extend_from_slice(&[if key { 0x65 } else { 0x41 }, if key { 0x88 } else { 0xc0 }]);
    }
    v.resize(len, 0);
    v
}

/// A frame; `None` params are none (ingest sends them once): the first frame of a stream must carry some.
fn frame(key: bool, rtp: u32, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(
        avcc(key, len),
        key,
        rtp,
        Timestamp::from_unix_millis(0),
        p,
        disc,
    )
}

fn at(h: &Hub, c: &Fake, ms: u64, f: Frame) {
    c.0.store(ms, Ordering::SeqCst);
    h.publish(f);
}

fn show(items: &[HubItem]) -> Vec<String> {
    items
        .iter()
        .map(|i| match i {
            HubItem::Fragment(f) => format!("{}{}", if f.is_sync() { "K" } else { "d" }, f.seq()),
            HubItem::End(r) => format!("E:{}", r.as_str()),
            _ => "?".to_owned(),
        })
        .collect()
}

fn drain(sub: &mut Subscription) -> Vec<HubItem> {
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

fn seen(sub: &mut Subscription) -> Vec<String> {
    show(&drain(sub))
}

// ---- W is a hard cap (ADR 0008 section 1), memory charged by capacity (#401 carry-over) ----

/// The hub charges buffer **capacity** (the #401 carry-over), and `W` is a hard cap on everything the
/// window retains, the parameter sets included. A parameter set whose length passes `MAX_PARAM_SET_BYTES`
/// but whose buffer holds more than `W` must not be retained over the cap.
#[test]
fn a_parameter_set_with_a_huge_buffer_capacity_never_pushes_retained_bytes_over_w() {
    let (h, c) = hub();
    let mut sps = Vec::with_capacity(W + MIB);
    sps.extend_from_slice(&[0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2]);
    let p = H264Params::new(sps, vec![0x68, 1]);
    at(&h, &c, 0, frame(true, 0, 100, Some(p), false));
    assert!(
        h.retained_bytes() <= W,
        "W is a hard cap: retained {} > W {}",
        h.retained_bytes(),
        W
    );
}

/// The same with frames afterwards: the hub keeps working (it does not turn every later frame into an
/// "oversize" loss forever) or it refuses the parameter set; either way the cap holds. The parameters are
/// refused, so the next keyframe that brings valid ones starts the stream (changed in #411: the init gate).
#[test]
fn after_a_huge_capacity_parameter_set_the_window_still_respects_w_and_delivers() {
    let (h, c) = hub();
    let mut sps = Vec::with_capacity(W + MIB);
    sps.extend_from_slice(&[0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2]);
    at(
        &h,
        &c,
        0,
        frame(
            true,
            0,
            100,
            Some(H264Params::new(sps, vec![0x68, 1])),
            false,
        ),
    );
    assert!(
        h.subscribe().is_err(),
        "no init: the parameters were refused"
    );
    let mut sub = None;
    for n in 1..12u32 {
        let p = (n == 5).then(|| params(1));
        at(
            &h,
            &c,
            u64::from(n) * 40,
            frame(n % 5 == 0, n * 3600, 100, p, false),
        );
        assert!(h.retained_bytes() <= W, "frame {n}: {}", h.retained_bytes());
        if n == 5 {
            sub = Some(h.subscribe().unwrap());
        }
    }
    let got = seen(&mut sub.unwrap());
    assert_eq!(got, ["K1", "d2", "d3", "d4", "d5", "K6"]);
}

// ---- time rules ----

/// ADR 0008 section 1: a source stall of more than `source_stall_secs` ends the epoch. A subscriber
/// that joins after the stall bound has passed (the timer has not yet ticked) must not be handed the dead
/// epoch and then cut by the next frame: the join is an event of the hub too. It has no init segment to
/// take (changed in #411), and joins the next epoch.
#[test]
fn a_join_after_the_stall_bound_is_not_served_the_dead_epoch() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    c.0.store(10_001, Ordering::SeqCst); // stalled, no tick yet
    assert!(h.subscribe().is_err());
    assert_eq!(h.epoch(), 1);
    at(&h, &c, 10_500, frame(true, 900_000, 100, None, false));
    let mut late = h.subscribe().unwrap();
    at(&h, &c, 10_540, frame(false, 903_600, 100, None, false));
    assert_eq!(seen(&mut late), ["K1"], "the new epoch, from its start");
}

/// The crate documentation: "The timer rules run on every publish and in `tick`". During a loss every
/// publish is a dropped delta; a joiner that has not drained its burst within `join_burst_secs` must still
/// be ended `Lagged` by those publishes (no tick is called).
#[test]
fn the_join_burst_bound_runs_on_publishes_that_are_dropped_by_a_loss() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    for n in 1..5u32 {
        at(
            &h,
            &c,
            u64::from(n) * 40,
            frame(false, n * 3600, 100, None, false),
        );
    }
    let mut joiner = h.subscribe().unwrap(); // joined at 160 ms, burst of 5 frames, never reads
    // A loss at 200 ms, then 11 s of dropped deltas (25 fps, each one within the stall bound).
    at(&h, &c, 200, frame(false, 5 * 3600, 100, None, true));
    for n in 6..290u32 {
        at(
            &h,
            &c,
            u64::from(n) * 40,
            frame(false, n * 3600, 100, None, false),
        );
    }
    // 11.6 s after the join: the burst bound (10 s) has passed.
    let got = seen(&mut joiner);
    assert_eq!(
        got.last().map(String::as_str),
        Some("E:lagged"),
        "a stale joiner was served its burst: {got:?}"
    );
}

/// The same for lag rule (b): a reader past its burst whose trail exceeds 3 s keeps being served while every
/// publish is a dropped delta of a long loss, although the persistence bound passed long ago.
#[test]
fn lag_rule_b_runs_on_publishes_that_are_dropped_by_a_loss() {
    let (h, c) = hub_with(limits(|i| i.window_min_ms = 10_000));
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    // 10 fps, a keyframe every second, for 4 s: the reader never reads (trail 4 s > 3 s from 3.2 s).
    for n in 1..=40u32 {
        at(
            &h,
            &c,
            u64::from(n) * 100,
            frame(n % 10 == 0, n * 9000, 100, None, false),
        );
    }
    // A loss, then 5 s of dropped deltas. The trail stayed over the threshold from 3100 ms to 9000 ms.
    at(&h, &c, 4100, frame(false, 41 * 9000, 100, None, true));
    for n in 42..=90u32 {
        at(
            &h,
            &c,
            u64::from(n) * 100,
            frame(false, n * 9000, 100, None, false),
        );
    }
    let got = seen(&mut s);
    assert_eq!(
        got.last().map(String::as_str),
        Some("E:lagged"),
        "trail over 3 s for 5.9 s, still served: {} items, last {:?}",
        got.len(),
        got.last()
    );
}

// ---- epochs and params ----

/// ADR 0008 section 1: a non-keyframe carrying changed params is dropped (a loss), the epoch ends, and the
/// next epoch starts at the next keyframe **using those params** although that keyframe carries none.
#[test]
fn a_params_change_on_a_delta_is_held_until_the_next_keyframe() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut a = h.subscribe().unwrap();
    at(&h, &c, 40, frame(false, 3600, 100, Some(params(2)), false));
    assert_eq!(h.epoch(), 1);
    assert_eq!(seen(&mut a).last().map(String::as_str), Some("E:restarted"));
    at(&h, &c, 80, frame(false, 7200, 100, None, false)); // still waiting
    at(&h, &c, 120, frame(true, 10_800, 100, None, false));
    let mut b = h.subscribe().unwrap();
    assert!(
        b.init()
            .init_segment
            .windows(5)
            .any(|w| w == [0x68, 0xce, 0x38, 0x80, 2]),
        "the new init is built from the held params"
    );
    at(&h, &c, 160, frame(false, 14_400, 100, None, false));
    assert_eq!(seen(&mut b), ["K1"]);
}

/// An overrun keeps the epoch and the parameter sets: a joiner after it gets the kept init, and the next
/// keyframe starts its window.
#[test]
fn a_joiner_after_an_overrun_gets_the_kept_init_before_the_next_keyframe() {
    let (h, c) = hub_with(limits(|i| {
        i.window_max_entries = 256;
        i.window_min_ms = 10_000;
    }));
    at(&h, &c, 0, frame(true, 0, 100, Some(params(7)), false));
    for n in 1..=257u32 {
        at(
            &h,
            &c,
            u64::from(n),
            frame(false, n * 3600, 100, None, false),
        );
    }
    assert_eq!(h.retained_entries(), 0, "overrun");
    assert_eq!(h.epoch(), 0);
    let mut j = h.subscribe().unwrap();
    assert!(
        j.init()
            .init_segment
            .windows(5)
            .any(|w| w == [0x68, 0xce, 0x38, 0x80, 7])
    );
    at(&h, &c, 400, frame(true, 300 * 3600, 100, None, false));
    at(&h, &c, 440, frame(false, 301 * 3600, 100, None, false));
    // The writer's sequence goes on across the overrun; the stale delta it held is not in the window.
    assert_eq!(seen(&mut j), ["K259"]);
}

/// Fragments never carry the parameter sets inline: the access unit is the frame's own bytes.
#[test]
fn delivered_fragments_carry_the_access_unit_and_no_parameter_nal_units() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, frame(false, 3600, 100, Some(params(1)), false));
    let mut n = 0;
    for i in drain(&mut s) {
        if let HubItem::Fragment(f) = i {
            n += 1;
            assert_eq!(f.au().as_ref(), avcc(f.is_sync(), 100).as_slice());
        }
    }
    assert_eq!(n, 1);
}

// ---- bounded memory: an oracle over random traffic ----

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Random frame sizes (up to 9 MiB, so some are oversize relative to a lone GOP), random spare capacity,
/// random keyframes, losses and params changes; 64 subscribers, some reading, some stalled. After every
/// publish the retained bytes stay within `W`, the entries within the entry bound, and no reader sees a
/// non-increasing seq or a delta right after a `Skipped`.
#[test]
fn random_traffic_keeps_w_and_the_entry_bound_and_reader_invariants() {
    for seed in 1..=6u64 {
        let (h, c) = hub_with(limits(|i| {
            i.max_streams = 64;
            i.window_max_entries = 256;
        }));
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
        let mut subs: Vec<Option<Subscription>> =
            (0..64).map(|_| Some(h.subscribe().unwrap())).collect();
        let mut last: Vec<Option<(u64, u64, u32)>> = vec![None; 64];
        let mut ms = 0u64;
        for n in 1..1500u32 {
            ms += 1 + r.next() % 60;
            let len = match r.next() % 20 {
                0 => (r.next() % (9 * MIB as u64)) as usize,
                1..=3 => (r.next() % MIB as u64) as usize,
                _ => (r.next() % 20_000) as usize,
            };
            let key = r.next() % 12 == 0;
            let mut data = avcc(key, len);
            data.reserve_exact((r.next() % 4096) as usize);
            let p = (r.next() % 200 == 0).then(|| params((r.next() % 3) as u8));
            let f = Frame::new(
                data,
                key,
                n.wrapping_mul(3600),
                Timestamp::from_unix_millis(0),
                p,
                r.next() % 50 == 0,
            );
            at(&h, &c, ms, f);
            assert!(
                h.retained_bytes() <= W,
                "seed {seed} n {n}: {}",
                h.retained_bytes()
            );
            assert!(h.retained_entries() <= 256, "seed {seed} n {n}");
            for (i, slot) in subs.iter_mut().enumerate() {
                if i % 4 == 0 {
                    continue; // stalled
                }
                let reads = if i % 4 == 1 { 100 } else { 1 };
                for _ in 0..reads {
                    let Some(s) = slot.as_mut() else { break };
                    match s.try_next() {
                        None => break,
                        Some(HubItem::Fragment(f)) => {
                            match last[i] {
                                // The first fragment is a keyframe; then no hole in seq and no time jump.
                                None => assert!(f.is_sync(), "seed {seed} sub {i}"),
                                Some((seq, tfdt, dur)) => {
                                    assert_eq!(f.seq(), seq + 1, "seed {seed} sub {i}");
                                    assert_eq!(f.tfdt(), tfdt + u64::from(dur), "seed {seed}");
                                }
                            }
                            last[i] = Some((f.seq(), f.tfdt(), f.duration()));
                        }
                        Some(HubItem::End(_)) => {
                            *slot = h.subscribe().ok();
                            last[i] = None;
                            break;
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
}

// ---- SEC-9: no lost wake-up under real concurrency ----

/// Several producer clones on threads, readers parked in `next().await`, each on its own thread and
/// runtime. Every reader must end once the last producer drops; seq strictly increases, stamps never go back.
#[test]
fn concurrent_producers_and_parked_readers_all_finish_without_a_lost_wakeup() {
    struct Step(AtomicU64);
    impl MonotonicClock for Step {
        fn now(&self) -> MonoMs {
            MonoMs::from_millis(self.0.fetch_add(1, Ordering::SeqCst) / 16)
        }
    }
    for round in 0..20u32 {
        let h = LiveHub::new(
            CameraId::new("cam-adv403c").unwrap(),
            StreamRole::Main,
            limits(|i| i.max_streams = 16),
            Step(AtomicU64::new(0)),
        );
        h.publish(frame(true, 0, 64, Some(params(1)), false));
        let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();
        let mut readers = Vec::new();
        for _ in 0..12 {
            let mut s = h.subscribe().unwrap();
            let tx = done_tx.clone();
            readers.push(std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                let r = rt.block_on(async move {
                    let mut last_seq = 0u64;
                    let mut last_at = 0u64;
                    loop {
                        match s.next().await {
                            HubItem::Fragment(f) => {
                                if f.seq() <= last_seq {
                                    return Err(format!("seq {} after {last_seq}", f.seq()));
                                }
                                if f.at().as_millis() < last_at {
                                    return Err("stamp went back".to_owned());
                                }
                                last_seq = f.seq();
                                last_at = f.at().as_millis();
                            }
                            HubItem::End(_) => return Ok(()),
                            _ => {}
                        }
                    }
                });
                let _ = tx.send(r);
            }));
        }
        let mut producers = Vec::new();
        for p in 0..3u32 {
            let hp = h.clone();
            producers.push(std::thread::spawn(move || {
                for n in 0..400u32 {
                    hp.publish(frame(
                        n % 25 == 0,
                        (p * 1000 + n) * 3600,
                        64,
                        None,
                        n % 97 == 3,
                    ));
                    if n % 50 == 0 {
                        hp.tick();
                    }
                }
            }));
        }
        for t in producers {
            t.join().unwrap();
        }
        drop(h);
        for _ in 0..12 {
            let r = done_rx
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("round {round}: a reader hung (lost wake-up)"));
            r.unwrap();
        }
        for t in readers {
            t.join().unwrap();
        }
    }
}

/// A reader parked in `next().await` on a drained cursor is woken by a `tick` that ends the epoch (stall).
#[test]
fn a_parked_reader_is_woken_by_a_tick_that_ends_the_epoch() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, 100, Some(params(1)), false));
    at(&h, &c, 40, frame(false, 3600, 100, None, false));
    let mut s = h.subscribe().unwrap();
    assert_eq!(seen(&mut s), ["K1"]);
    let (done_tx, done_rx) = mpsc::channel::<String>();
    let t = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let out = rt.block_on(async move { show(&[s.next().await]) });
        let _ = done_tx.send(out.join(","));
    });
    c.0.store(10_041, Ordering::SeqCst);
    h.tick();
    let out = done_rx
        .recv_timeout(Duration::from_secs(60))
        .expect("the parked reader was not woken");
    t.join().unwrap();
    assert_eq!(out, "E:source_lost");
    let _ = LiveEndReason::Lagged;
}
