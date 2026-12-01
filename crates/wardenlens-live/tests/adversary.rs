//! Adversary tests for the live hub (PR #401, ticket #299). Public API only; no sleeps, no real clock
//! (TEST-5). Threads are coordinated with channels; the only real time is a generous hang guard.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::many_single_char_names,
    clippy::manual_is_multiple_of,
    reason = "an integration test: unwrap and plain arithmetic are the assertions, and the clippy.toml test allowances only cover unit tests"
)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{HubItem, LiveEndReason, LiveHub, LiveLimits, LiveLimitsInput, Subscription};

const MIB: usize = 1024 * 1024;
/// The smallest legal `live.window_bytes` (ADR 0008 section 1: 18 MiB, core's range floor).
const Q: usize = 18 * MIB;
/// The largest frame ingest delivers (`wardenlens_ingest::frame::MAX_FRAME_BYTES`, ADR 0008 section 1).
const INGEST_MAX_FRAME_BYTES: usize = 8 * MIB;

struct StepClock(AtomicU64);

impl MonotonicClock for StepClock {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.fetch_add(1, Ordering::SeqCst) + 1)
    }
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

/// A frame (RTP timestamp 0: the media clock then advances one tick per frame). `None` params mean the
/// stream's usual ones: the hub refuses a frame without any before its first init segment.
fn frame(key: bool, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(
        avcc(key, len),
        key,
        0,
        Timestamp::from_unix_millis(0),
        Some(p.unwrap_or_else(|| params(1))),
        disc,
    )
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
        CameraId::new("cam-adv").unwrap(),
        StreamRole::Main,
        limits(subs, frames, bytes),
        StepClock(AtomicU64::new(0)),
    )
}

fn drain(sub: &mut Subscription) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(item) = sub.try_next() {
        let end = matches!(item, HubItem::End(_));
        out.push(match item {
            HubItem::Fragment(f) => format!("{}{}", if f.is_sync() { "K" } else { "d" }, f.seq()),
            HubItem::End(r) => format!("E:{}", r.as_str()),
            _ => "?".to_owned(),
        });
        if end {
            break;
        }
    }
    out
}

// ---- producer gone ----

/// When every `LiveHub` handle is dropped (the source task ended or failed without calling `close`), no frame
/// can ever arrive again; a subscriber must learn that (`End`), not wait forever holding its slot and the
/// transport's live permit. `HubError::Closed` documents "shutdown or the source is gone".
#[test]
fn dropping_every_hub_handle_ends_the_subscribers() {
    let h = hub_with(4, 8, Q);
    h.publish(frame(true, 100, None, false));
    let mut sub = h.subscribe().unwrap();
    h.publish(frame(false, 100, None, false));
    drop(h);
    assert_eq!(drain(&mut sub), vec!["K1", "E:source_lost"]);
}

// ---- limits against the frames ingest delivers ----

/// ADR 0008 section 1: the window range starts at 18 MiB "so one maximum keyframe ... always fit[s]". A
/// window below one maximum ingest frame (8 MiB + 256) makes such a keyframe undeliverable to every
/// subscriber forever; the limits must refuse it. (Changed in #403: `LiveLimits` is core's, and the key is
/// `live.window_bytes`; the assertion is the same.)
#[test]
fn limits_refuse_a_window_that_cannot_hold_one_maximum_ingest_frame() {
    for too_small in [INGEST_MAX_FRAME_BYTES, MIB, Q - 1] {
        let r = LiveLimits::new(LiveLimitsInput {
            window_bytes: too_small as u64,
            ..LiveLimitsInput::default()
        });
        assert!(
            r.is_err(),
            "window_bytes {too_small} cannot hold one maximum ingest frame"
        );
    }
    assert!(
        LiveLimits::new(LiveLimitsInput {
            window_bytes: Q as u64,
            ..LiveLimitsInput::default()
        })
        .is_ok()
    );
}

/// Behavioural form of the same defect: with the smallest legal window (18 MiB), a camera that sends 2 MiB
/// keyframes (well inside ingest's 8 MiB) is never shown to any viewer, and a GOP joiner gets nothing.
#[test]
fn a_keyframe_ingest_can_deliver_reaches_a_subscriber_under_legal_limits() {
    let h = hub_with(4, 8, Q);
    h.publish(frame(true, 2 * MIB, None, false));
    let mut sub = h.subscribe().unwrap();
    for _ in 0..3 {
        h.publish(frame(false, 100, None, false));
        h.publish(frame(true, 2 * MIB, None, false));
    }
    let items = drain(&mut sub);
    assert!(
        items.iter().any(|s| s.starts_with('K')),
        "no keyframe was ever delivered: {items:?}"
    );
}

/// P2 minimality: a frame that cannot fit even an empty queue cannot be helped by dropping the queue, yet the
/// hub drops the reader's already-queued, decodable frames before giving up on it.
#[test]
fn an_undeliverable_frame_does_not_discard_already_queued_frames() {
    let h = hub_with(4, 8, Q);
    h.publish(frame(true, 100, None, false)); // 1
    let mut sub = h.subscribe().unwrap();
    h.publish(frame(false, 100, None, false)); // 2
    h.publish(frame(false, Q, None, false)); // 3: can never fit
    h.publish(frame(true, 100, None, false)); // 4
    h.publish(frame(false, 100, None, false)); // 5
    let items = drain(&mut sub);
    // Changed in #411 (ADR 0008 section 1, Loss): the fragment before the loss spans the gap, no `Skipped`.
    assert_eq!(items, vec!["K1", "d2", "K3"]);
}

// ---- params of the cached GOP ----

/// A joiner must be able to decode its first keyframe: the init segment it gets is the one that keyframe was
/// encoded with. ADR 0008 section 1: a frame whose params differ ends the epoch and clears the window, so
/// there is no cached keyframe left to mismatch. There is no joiner until the new epoch has its init segment
/// (changed in #411), and that init is built from the new params.
#[test]
fn a_joiner_never_gets_an_init_that_does_not_match_its_keyframe() {
    let h = hub_with(4, 8, Q);
    h.publish(frame(true, 100, Some(params(1)), false));
    h.publish(frame(false, 100, Some(params(2)), false));
    assert!(h.subscribe().is_err(), "no init until the next keyframe");
    h.publish(Frame::new(
        avcc(true, 100),
        true,
        0,
        Timestamp::from_unix_millis(0),
        None,
        false,
    ));
    let mut joiner = h.subscribe().unwrap();
    assert!(
        joiner
            .init()
            .init_segment
            .windows(5)
            .any(|w| w == [0x68, 0xce, 0x38, 0x80, 2]),
        "the init carries params 2"
    );
    h.publish(frame(false, 100, Some(params(2)), false));
    assert_eq!(drain(&mut joiner), vec!["K1"]);
}

// ---- ordering of seq and the monotonic stamp with two producer handles ----

/// A clock whose third reading blocks until the test releases it (the first is a publish and the second the
/// subscribe's join time, so the blocked reading is the second publish).
struct GateClock {
    n: AtomicU64,
    entered: Mutex<mpsc::Sender<()>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl MonotonicClock for GateClock {
    fn now(&self) -> MonoMs {
        let v = self.n.fetch_add(1, Ordering::SeqCst) + 1;
        if v == 3 {
            let _ = self.entered.lock().unwrap().send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30));
        }
        MonoMs::from_millis(v)
    }
}

/// `LiveHub` is `Clone` ("another handle to the same hub"), so two handles can publish. The stamp is read
/// before the lock, so a later `seq` can carry an earlier `at`: `at` must not go backwards along `seq`.
#[test]
fn the_monotonic_stamp_never_goes_backwards_along_seq() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let h = LiveHub::new(
        CameraId::new("cam-adv").unwrap(),
        StreamRole::Main,
        limits(4, 8, Q),
        GateClock {
            n: AtomicU64::new(0),
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        },
    );
    h.publish(frame(true, 100, None, false));
    let mut sub = h.subscribe().unwrap();
    let h2 = h.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        h2.publish(frame(false, 100, None, false));
        let _ = done_tx.send(());
    });
    entered_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("first publisher reached the clock");
    h.publish(frame(false, 100, None, false));
    release_tx.send(()).unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("first publisher finished");
    t.join().unwrap();
    let mut stamps = Vec::new();
    while let Some(item) = sub.try_next() {
        if let HubItem::Fragment(f) = item {
            stamps.push((f.seq(), f.at().as_millis()));
        }
    }
    assert_eq!(stamps.len(), 2);
    assert!(
        stamps.windows(2).all(|w| w[0].1 <= w[1].1),
        "(seq, at) = {stamps:?}"
    );
}

// ---- hostile floods: bounds hold ----

/// Changed in #403: there is no per-subscriber queue to bound. The window is bounded whatever the readers
/// do (here: a stalled one and a reader), and the stalled one ends instead of resuming (ADR 0008 lag rule
/// (a) or an epoch end for the params flood).
#[test]
fn a_params_flood_and_a_discontinuity_flood_keep_the_window_bounded() {
    let h = hub_with(4, 4, Q);
    h.publish(frame(true, 200, Some(params(0)), false));
    let mut stalled = h.subscribe().unwrap();
    let mut reader = h.subscribe().unwrap();
    // The active reader's accounting: what it is handed is contiguous (no hole, no time jump), and every end
    // is a `Restarted` (every frame changes the params).
    let (mut last, mut ends, mut frags) = (None::<(u64, u64, u32)>, 0u32, 0u32);
    for i in 1..10_000u32 {
        // The params change every fifth frame (a frame that repeats them is no change), so some GOPs live.
        let tag = u8::try_from((i / 5) % 251).unwrap();
        let key = i % 3 == 0;
        h.publish(frame(key, 200, Some(params(tag)), i % 2 == 1));
        assert!(h.retained_bytes() <= Q, "window {}", h.retained_bytes());
        assert!(h.retained_entries() <= 4096);
        {
            while let Some(item) = reader.try_next() {
                match item {
                    HubItem::Fragment(f) => {
                        frags += 1;
                        if let Some((seq, tfdt, dur)) = last {
                            assert_eq!(f.seq(), seq + 1, "a hole in seq");
                            assert_eq!(f.tfdt(), tfdt + u64::from(dur), "a time jump");
                        }
                        last = Some((f.seq(), f.tfdt(), f.duration()));
                    }
                    HubItem::End(r) => {
                        assert_eq!(r, LiveEndReason::Restarted, "a params flood ends the epoch");
                        ends += 1;
                        // The next epoch starts at its next keyframe: join once its init exists.
                        reader = loop {
                            if let Ok(s) = h.subscribe() {
                                break s;
                            }
                            h.publish(frame(true, 200, Some(params(tag)), false));
                        };
                        last = None;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(ends > 0 && frags > 0, "the flood reached both paths");
    assert_eq!(drain(&mut stalled).last(), Some(&"E:restarted".to_owned()));
}

// ---- churn simulation with joiners, params and a naive oracle ----

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

struct Reader {
    sub: Subscription,
    last: Option<(u64, u64, u32)>,
    dead: bool,
}

/// Subscribers join and leave mid-stream, params change on keyframes, frames have gaps and big sizes. For
/// every reader: the first fragment is a keyframe, `seq` rises by one and each `tfdt` is the previous one plus
/// its duration (a loss is no hole: the held fragment spans it), and only `Restarted` or `Lagged` end it.
#[test]
fn churn_simulation_keeps_every_reader_consistent() {
    for seed in 1..30u64 {
        let h = hub_with(6, 6, Q);
        h.publish(frame(true, 100, Some(params(0)), false));
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut readers: Vec<Reader> = Vec::new();
        for step in 0..1500 {
            let r = rng.next();
            match r % 10 {
                0 if readers.len() < 6 => {
                    if let Ok(sub) = h.subscribe() {
                        readers.push(Reader {
                            sub,
                            last: None,
                            dead: false,
                        });
                    }
                }
                1 if !readers.is_empty() => {
                    let i = (rng.next() as usize) % readers.len();
                    readers.swap_remove(i);
                }
                _ => {
                    let k = rng.next();
                    let key = k % 5 == 0;
                    let p = (key && k % 3 == 0).then(|| params(u8::try_from(step % 200).unwrap()));
                    let len = if k % 17 == 0 {
                        INGEST_MAX_FRAME_BYTES
                    } else {
                        100
                    };
                    h.publish(frame(key, len, p, !key && k % 23 == 0));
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
                        HubItem::Fragment(f) => {
                            match rd.last {
                                None => assert!(f.is_sync(), "seed {seed}: first is key"),
                                Some((seq, tfdt, dur)) => {
                                    assert_eq!(f.seq(), seq + 1, "seed {seed} step {step}");
                                    assert_eq!(f.tfdt(), tfdt + u64::from(dur), "seed {seed}");
                                }
                            }
                            rd.last = Some((f.seq(), f.tfdt(), f.duration()));
                        }
                        // Changed in #403: a params change on a keyframe ends the epoch (every reader
                        // ends), and a reader off the window ends `Lagged`.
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
                assert!(h.retained_bytes() <= Q);
            }
            readers.retain(|r| !r.dead);
            assert_eq!(h.subscriber_count(), readers.len());
        }
    }
}

// ---- type-level: usable from a spawned task ----

fn assert_send<T: Send>(_: &T) {}
fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn subscription_and_its_next_future_are_send() {
    assert_send_sync::<Subscription>();
    assert_send_sync::<LiveHub<StepClock>>();
    let h = hub_with(1, 4, Q);
    h.publish(frame(true, 100, None, false));
    let mut sub = h.subscribe().unwrap();
    let fut = sub.next();
    assert_send(&fut);
}

// ---- the cap: exact boundary under churn ----

#[test]
fn the_cap_is_exact_and_slots_are_reusable_many_times() {
    let h = hub_with(3, 4, Q);
    h.publish(frame(true, 100, None, false));
    for _ in 0..100 {
        let a = h.subscribe().unwrap();
        let b = h.subscribe().unwrap();
        let c = h.subscribe().unwrap();
        assert!(h.subscribe().is_err());
        drop(b);
        let d = h.subscribe().unwrap();
        assert!(h.subscribe().is_err());
        drop((a, c, d));
        assert_eq!(h.subscriber_count(), 0);
    }
}
