//! Round-2 adversary tests for the live hub (PR #401, ticket #299). Public API only; no sleeps and no real
//! clock (TEST-5). The only real time is a generous hang guard (`recv_timeout`).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::many_single_char_names,
    clippy::manual_is_multiple_of,
    clippy::too_many_lines,
    reason = "an integration test: unwrap and plain arithmetic are the assertions, and the clippy.toml test allowances only cover unit tests"
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{
    FRAME_OVERHEAD_BYTES, HubItem, LiveEndReason, LiveFrame, LiveHub, LiveLimits, LiveLimitsInput,
    MAX_PARAM_SET_BYTES, Subscription,
};

const MIB: usize = 1024 * 1024;
const Q: usize = 18 * MIB;

struct StepClock(AtomicU64);

impl MonotonicClock for StepClock {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

/// The legal limits for `subs` subscribers and a window of `bytes`. `_frames` was #299's per-subscriber queue
/// length; ADR 0008's entry bound is `window_max_entries` (at least 256), left at its default here.
fn limits(subs: usize, _frames: usize, bytes: usize) -> LiveLimits {
    let subs = u32::try_from(subs).unwrap();
    LiveLimits::new(LiveLimitsInput {
        max_streams: subs,
        max_streams_per_principal: subs.min(16),
        remote_streams: subs.min(8),
        remote_streams_per_principal: subs.min(4),
        window_bytes: bytes as u64,
        ..LiveLimitsInput::default()
    })
    .unwrap()
}

fn hub_with(subs: usize, frames: usize, bytes: usize) -> LiveHub<StepClock> {
    LiveHub::new(
        CameraId::new("cam-adv2").unwrap(),
        StreamRole::Main,
        limits(subs, frames, bytes),
        StepClock(AtomicU64::new(0)),
    )
}

fn params(tag: u8) -> H264Params {
    H264Params::new(vec![0x67, tag], vec![0x68, tag])
}

fn frame(key: bool, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(
        vec![0u8; len],
        key,
        0,
        Timestamp::from_unix_millis(0),
        p,
        disc,
    )
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

// ---- close on drop wakes a parked async reader ----

/// The source task drops its (last) handle while a reader is parked inside `next().await`: the reader must
/// wake, drain and get `End`, not sleep forever.
#[test]
fn dropping_the_last_handle_wakes_a_reader_parked_in_next() {
    let h = hub_with(2, 8, Q);
    let mut sub = h.subscribe().unwrap();
    h.publish(frame(true, 10, Some(params(1)), false));
    let (parked_tx, parked_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<Vec<String>>();
    let t = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let out = rt.block_on(async move {
            let mut seen = Vec::new();
            loop {
                // Signal once both items were read (changed in #403: there is no `queued()`), so the drop
                // happens while (or before) we park.
                if seen.len() == 2 {
                    let _ = parked_tx.send(());
                }
                match sub.next().await {
                    HubItem::Params(_) => seen.push("P".to_owned()),
                    HubItem::Frame(f) => seen.push(format!("F{}", f.seq())),
                    HubItem::Skipped { frames } => seen.push(format!("S{frames}")),
                    HubItem::End(r) => {
                        seen.push(format!("E:{}", r.as_str()));
                        break;
                    }
                    _ => seen.push("?".to_owned()),
                }
            }
            seen
        });
        let _ = done_tx.send(out);
    });
    parked_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("reader drained its queue");
    drop(h);
    let seen = done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("a parked reader must wake with End when the last handle drops");
    t.join().unwrap();
    assert_eq!(seen, vec!["P", "F1", "E:source_lost"]);
}

// ---- a randomised oracle for params, gaps and discontinuities ----

struct Reader {
    sub: Subscription,
    last: Option<u64>,
    reported: u64,
    cur: Option<Arc<H264Params>>,
    dead: bool,
}

fn rejected_params() -> H264Params {
    H264Params::new(vec![0x67; MAX_PARAM_SET_BYTES + 1], vec![0x68, 0])
}

/// Joiners, leavers, a stalled reader, params changes (valid, repeated and rejected), discontinuities and
/// undeliverable frames. For every delivered frame: when the hub's params in force at that frame are known,
/// the reader's last `Params` item equals them ("Params precedes the first frame that uses them"); no delta
/// with `discontinuity` is ever delivered; seqs increase; every gap equals the skips reported since the
/// previous frame and lands on a keyframe; the first frame is a keyframe.
#[test]
fn every_delivered_frame_is_decodable_with_the_params_the_reader_last_received() {
    for seed in 1..60u64 {
        let h = hub_with(6, 8, Q);
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut readers: Vec<Reader> = Vec::new();
        // The params in force after each published seq (None: unknown, e.g. after a rejection).
        let mut in_force: Option<H264Params> = None;
        let mut oracle: BTreeMap<u64, Option<H264Params>> = BTreeMap::new();
        let mut seq = 0u64;
        let mut next_tag = 1u8;
        for step in 0..1500 {
            let r = rng.next();
            match r % 12 {
                0 if readers.len() < 6 => readers.push(Reader {
                    sub: h.subscribe().unwrap(),
                    last: None,
                    reported: 0,
                    cur: None,
                    dead: false,
                }),
                1 if !readers.is_empty() => {
                    let i = (rng.next() as usize) % readers.len();
                    readers.swap_remove(i);
                }
                _ => {
                    let k = rng.next();
                    let key = k % 5 == 0;
                    let p = match (k >> 8) % 30 {
                        0..=2 => {
                            next_tag = next_tag.wrapping_add(1).max(1);
                            Some(params(next_tag))
                        }
                        3 => in_force.clone(),
                        4 => Some(rejected_params()),
                        _ => None,
                    };
                    let disc = (k >> 16) % 12 == 0;
                    let len = if (k >> 24) % 300 == 0 {
                        Q
                    } else {
                        ((k >> 32) % 3000) as usize
                    };
                    if let Some(pp) = &p {
                        if pp.sps.len() <= MAX_PARAM_SET_BYTES
                            && pp.pps.len() <= MAX_PARAM_SET_BYTES
                        {
                            in_force = Some(pp.clone());
                        } else {
                            in_force = None;
                        }
                    }
                    h.publish(frame(key, len, p, disc));
                    seq += 1;
                    oracle.insert(seq, in_force.clone());
                }
            }
            let n = readers.len();
            for (i, rd) in readers.iter_mut().enumerate() {
                let take = if i == 0 {
                    0
                } else {
                    (rng.next() % 6) as usize * (i % n + 1)
                };
                for _ in 0..take {
                    let Some(item) = rd.sub.try_next() else { break };
                    match item {
                        HubItem::Params(p) => rd.cur = Some(p),
                        HubItem::Skipped { frames } => {
                            assert!(frames > 0, "seed {seed} step {step}: empty skip marker");
                            rd.reported += frames;
                        }
                        HubItem::Frame(f) => {
                            let s = f.seq();
                            let fr = f.frame();
                            assert!(
                                fr.is_keyframe || !fr.discontinuity,
                                "seed {seed} step {step}: delivered an undecodable delta {s}"
                            );
                            if let Some(Some(want)) = oracle.get(&s) {
                                assert_eq!(
                                    rd.cur.as_deref(),
                                    Some(want),
                                    "seed {seed} step {step}: frame {s} delivered under stale params"
                                );
                            }
                            match rd.last {
                                None => assert!(
                                    fr.is_keyframe,
                                    "seed {seed}: first frame {s} is a delta"
                                ),
                                Some(prev) => {
                                    assert!(s > prev);
                                    assert_eq!(
                                        s - prev - 1,
                                        rd.reported,
                                        "seed {seed} step {step}: gap before {s}"
                                    );
                                    if s - prev > 1 {
                                        assert!(
                                            fr.is_keyframe,
                                            "seed {seed}: resume at a delta {s}"
                                        );
                                    }
                                }
                            }
                            rd.reported = 0;
                            rd.last = Some(s);
                        }
                        // Changed in #403: a params change or a rejected parameter set ends the epoch.
                        HubItem::End(r) => {
                            assert!(
                                matches!(r, LiveEndReason::Restarted | LiveEndReason::Lagged),
                                "seed {seed}: an open hub with a steady clock ended a reader with {r:?}"
                            );
                            rd.dead = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            readers.retain(|r| !r.dead);
        }
    }
}

// ---- memory across subscribers (SEC-2) ----

fn charge(f: &LiveFrame) -> usize {
    let p = f
        .frame()
        .params
        .as_ref()
        .map_or(0, |p| p.sps.len() + p.pps.len());
    f.frame().data.len() + p + FRAME_OVERHEAD_BYTES
}

/// ADR 0008 section 1: the window is the only store, hard-capped at `W`, so the distinct frames any set of
/// readers can read at one moment fit in `W` (changed in #403 from #299's "largest queue plus the GOP cache
/// plus one frame per subscriber"). At a random stop point, every frame readable through any subscriber and
/// a joiner must fit `W`.
#[test]
fn frames_retained_across_all_readers_stay_within_the_window_cap() {
    const SUBS: usize = 5;
    for seed in 1..25u64 {
        let h = hub_with(SUBS + 1, 64, Q);
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        let mut subs: Vec<Subscription> = Vec::new();
        let stop = 50 + (rng.next() % 300) as usize;
        for _ in 0..stop {
            let r = rng.next();
            match r % 10 {
                0 if subs.len() < SUBS => subs.push(h.subscribe().unwrap()),
                1 if !subs.is_empty() => {
                    let i = (rng.next() as usize) % subs.len();
                    subs.swap_remove(i);
                }
                _ => {
                    let key = (r >> 8) % 6 == 0;
                    let disc = (r >> 16) % 25 == 0;
                    let len = MIB / 2 + ((r >> 24) as usize % (3 * MIB));
                    h.publish(frame(key, len, None, disc));
                }
            }
            for (i, s) in subs.iter_mut().enumerate() {
                // Reader i reads with probability i/SUBS per step: reader 0 stalls.
                if (rng.next() % SUBS as u64) < i as u64 {
                    let _ = s.try_next();
                }
            }
        }
        let mut held: BTreeMap<u64, usize> = BTreeMap::new();
        let mut joiner = h.subscribe().unwrap();
        for s in subs.iter_mut().chain(std::iter::once(&mut joiner)) {
            // `End` repeats forever (a reader off the window ends `Lagged`, changed in #403), so stop at it.
            while let Some(item) = s.try_next() {
                match item {
                    HubItem::Frame(f) => {
                        held.insert(f.seq(), charge(&f));
                    }
                    HubItem::End(_) => break,
                    _ => {}
                }
            }
        }
        let total: usize = held.values().sum();
        let bound = Q;
        assert!(
            total <= bound,
            "seed {seed}: {total} bytes of distinct frames held, bound {bound}"
        );
    }
}
