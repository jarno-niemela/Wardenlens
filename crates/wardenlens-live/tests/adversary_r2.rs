//! Round-2 adversary tests for the live hub (PR #401, ticket #299). Public API only; no sleeps and no real
//! clock (TEST-5). The only real time is a generous hang guard (`recv_timeout`).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::manual_is_multiple_of,
    clippy::too_many_lines,
    reason = "an integration test: unwrap and plain arithmetic are the assertions, and the clippy.toml test allowances only cover unit tests"
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::live::LiveInit;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{
    FRAME_OVERHEAD_BYTES, HubFragment, HubItem, LiveEndReason, LiveHub, LiveLimits,
    LiveLimitsInput, MAX_PARAM_SET_BYTES, Subscription,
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

/// Valid parameter sets (a real SPS); the tag distinguishes them by the last PPS byte.
fn params(tag: u8) -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80, tag],
    )
}

/// The tag of the PPS in an init segment.
fn init_tag(init: &LiveInit) -> Option<u8> {
    init.init_segment.windows(5).find_map(|w| match w {
        [0x68, 0xce, 0x38, 0x80, t] => Some(*t),
        _ => None,
    })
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

/// A frame (RTP timestamp 0: the media clock then advances one tick per frame). `None` params are none
/// (ingest sends them once): a stream starts with a frame that carries some.
fn frame(key: bool, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(
        avcc(key, len),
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
    h.publish(frame(true, 100, Some(params(1)), false));
    let mut sub = h.subscribe().unwrap();
    h.publish(frame(false, 100, None, false));
    let (parked_tx, parked_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<Vec<String>>();
    let t = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let out = rt.block_on(async move {
            let mut seen = Vec::new();
            loop {
                // Signal once the fragment was read (changed in #403: there is no `queued()`), so the drop
                // happens while (or before) we park.
                if seen.len() == 1 {
                    let _ = parked_tx.send(());
                }
                match sub.next().await {
                    HubItem::Fragment(f) => seen.push(format!("F{}", f.seq())),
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
    assert_eq!(seen, vec!["F1", "E:source_lost"]);
}

// ---- a randomised oracle for params, gaps and discontinuities ----

struct Reader {
    sub: Subscription,
    last: Option<(u64, u64, u32)>,
    dead: bool,
}

fn rejected_params() -> H264Params {
    H264Params::new(vec![0x67; MAX_PARAM_SET_BYTES + 1], vec![0x68, 0])
}

/// Joiners, leavers, a stalled reader, params changes (valid, repeated and rejected), discontinuities and
/// undeliverable frames. A reader's init segment carries the params it joined under, so for every delivered
/// fragment they must equal the params in force now (a change ends the epoch before any frame under the new
/// ones could be delivered: "the init matches what the keyframe was encoded with"); the first fragment is a
/// keyframe, `seq` rises by one and each `tfdt` continues the previous fragment (a loss is spanned).
#[test]
fn every_delivered_fragment_is_decodable_with_the_init_the_reader_joined_under() {
    for seed in 1..60u64 {
        let h = hub_with(6, 8, Q);
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut readers: Vec<(Reader, Option<u8>)> = Vec::new();
        // The params in force (None: unknown, e.g. after a rejection).
        let mut in_force: Option<H264Params> = Some(params(1));
        h.publish(frame(true, 100, in_force.clone(), false));
        let mut next_tag = 1u8;
        for step in 0..1500 {
            let r = rng.next();
            match r % 12 {
                0 if readers.len() < 6 => {
                    if let Ok(sub) = h.subscribe() {
                        let tag = init_tag(sub.init());
                        readers.push((
                            Reader {
                                sub,
                                last: None,
                                dead: false,
                            },
                            tag,
                        ));
                    }
                }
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
                }
            }
            let n = readers.len();
            for (i, (rd, joined)) in readers.iter_mut().enumerate() {
                let take = if i == 0 {
                    0
                } else {
                    (rng.next() % 6) as usize * (i % n + 1)
                };
                for _ in 0..take {
                    let Some(item) = rd.sub.try_next() else { break };
                    match item {
                        HubItem::Fragment(f) => {
                            assert_eq!(
                                *joined,
                                in_force.as_ref().and_then(|p| p.pps.get(4).copied()),
                                "seed {seed} step {step}: fragment {} delivered under a stale init",
                                f.seq()
                            );
                            match rd.last {
                                None => assert!(f.is_sync(), "seed {seed}: first is a delta"),
                                Some((seq, tfdt, dur)) => {
                                    assert_eq!(f.seq(), seq + 1, "seed {seed} step {step}");
                                    assert_eq!(f.tfdt(), tfdt + u64::from(dur), "seed {seed}");
                                }
                            }
                            rd.last = Some((f.seq(), f.tfdt(), f.duration()));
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
            readers.retain(|(r, _)| !r.dead);
        }
    }
}

// ---- memory across subscribers (SEC-2) ----

fn charge(f: &HubFragment) -> usize {
    f.bytes().len() + FRAME_OVERHEAD_BYTES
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
        h.publish(frame(true, 100, Some(params(1)), false));
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        let mut subs: Vec<Subscription> = Vec::new();
        let stop = 50 + (rng.next() % 300) as usize;
        for _ in 0..stop {
            let r = rng.next();
            match r % 10 {
                0 if subs.len() < SUBS => subs.extend(h.subscribe()),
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
        let mut joiner = h.subscribe().ok();
        for s in subs.iter_mut().chain(joiner.as_mut()) {
            // `End` repeats forever (a reader off the window ends `Lagged`, changed in #403), so stop at it.
            while let Some(item) = s.try_next() {
                match item {
                    HubItem::Fragment(f) => {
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
