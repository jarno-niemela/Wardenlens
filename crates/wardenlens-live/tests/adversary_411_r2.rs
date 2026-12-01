//! Adversary round 2 for PR #425 (ticket #411): the `make_room` loop, the key writer's reset, and stream
//! consistency of every subscription under a seeded random workload. Public API only; injected clock only.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::trivially_copy_pass_by_ref,
    reason = "an integration test: unwrap and plain arithmetic are the assertions"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::live::Mode;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{
    HubFragment, HubItem, LiveEndReason, LiveHub, LiveLimits, LiveLimitsInput, Subscription,
};

const MIB: usize = 1024 * 1024;
const W: usize = 18 * MIB;

struct Clk(Arc<AtomicU64>);
impl MonotonicClock for Clk {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.load(Ordering::SeqCst))
    }
}
type Hub = LiveHub<Clk>;

fn hub_with(entries: u32) -> (Hub, Arc<AtomicU64>) {
    let l = LiveLimits::new(LiveLimitsInput {
        window_bytes: W as u64,
        window_max_entries: entries,
        ..LiveLimitsInput::default()
    })
    .unwrap();
    let t = Arc::new(AtomicU64::new(1000));
    let h = LiveHub::new(
        CameraId::new("cam-adv411r2").unwrap(),
        StreamRole::Main,
        l,
        Clk(Arc::clone(&t)),
    );
    (h, t)
}

fn params(v: u8) -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80, v],
    )
}

fn avcc(key: bool, len: usize, tag: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&u32::try_from(len - 4).unwrap().to_be_bytes());
    v.extend_from_slice(&[if key { 0x65 } else { 0x41 }, if key { 0x88 } else { 0xc0 }]);
    v.resize(len, tag);
    v
}

fn frame(key: bool, rtp: u32, len: usize, p: Option<u8>, disc: bool) -> Frame {
    Frame::new(
        avcc(key, len, 0),
        key,
        rtp,
        Timestamp::from_unix_millis(0),
        p.map(params),
        disc,
    )
}

fn find(hay: &[u8], tag: &[u8; 4]) -> Option<usize> {
    hay.windows(4).position(|w| w == tag)
}

/// The fragment's own bytes agree with its accessors: `mfhd` = seq, `tfdt` (v1) = tfdt, the `mdat`
/// payload is `au()`, and the AU's NAL type matches `is_sync`.
fn check_bytes(f: &HubFragment) {
    let b = f.bytes();
    let m = find(b, b"mfhd").expect("mfhd");
    let seq = u32::from_be_bytes(b[m + 8..m + 12].try_into().unwrap());
    assert_eq!(u64::from(seq), f.seq(), "mfhd = seq()");
    let t = find(b, b"tfdt").expect("tfdt");
    assert_eq!(b[t + 4], 1, "tfdt v1");
    let tfdt = u64::from_be_bytes(b[t + 8..t + 16].try_into().unwrap());
    assert_eq!(tfdt, f.tfdt(), "tfdt box = tfdt()");
    let d = find(b, b"mdat").expect("mdat");
    let au = f.au();
    assert_eq!(&b[d + 4..], &au[..], "mdat payload = au()");
    let len = u32::from_be_bytes(au[..4].try_into().unwrap()) as usize;
    assert_eq!(len + 4, au.len(), "one AVCC NAL");
    assert_eq!(au[4] == 0x65, f.is_sync(), "nal type matches is_sync");
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Reader {
    sub: Subscription,
    keyframes: bool,
    last: Option<(u64, u64, u32)>,
    ended: Option<LiveEndReason>,
}

impl Reader {
    /// Reads up to `n` items and checks the stream rules of its mode. Returns the number of `mfhd` holes seen
    /// in a keyframes stream (strictly increasing is a hard rule; +1 is counted).
    fn read(&mut self, n: usize, ctx: &str) -> u64 {
        let mut holes = 0;
        for _ in 0..n {
            let Some(item) = self.sub.try_next() else {
                return holes;
            };
            match item {
                HubItem::End(r) => {
                    if let Some(prev) = self.ended {
                        assert_eq!(prev, r, "{ctx}: the end reason is stable");
                    }
                    self.ended = Some(r);
                    return holes;
                }
                HubItem::Fragment(f) => {
                    assert!(self.ended.is_none(), "{ctx}: a fragment after End");
                    check_bytes(&f);
                    if self.keyframes {
                        assert!(f.is_sync(), "{ctx}: a key view is a keyframe");
                        if let Some((s, t, _)) = self.last {
                            assert!(f.seq() > s, "{ctx}: key mfhd {} after {s}", f.seq());
                            assert!(f.tfdt() > t, "{ctx}: key tfdt {} after {t}", f.tfdt());
                            if f.seq() != s + 1 {
                                holes += 1;
                            }
                        }
                    } else {
                        match self.last {
                            None => {
                                assert!(f.is_sync(), "{ctx}: an all-frames stream starts at a key");
                            }
                            Some((s, t, d)) => {
                                assert_eq!(f.seq(), s + 1, "{ctx}: no all-frames mfhd hole");
                                assert_eq!(
                                    f.tfdt(),
                                    t + u64::from(d),
                                    "{ctx}: no all-frames tfdt jump (seq {})",
                                    f.seq()
                                );
                            }
                        }
                    }
                    self.last = Some((f.seq(), f.tfdt(), f.duration()));
                }
                _ => panic!("{ctx}: unknown item"),
            }
        }
        holes
    }
}

/// Seeded random workload: frame sizes from 200 B to just over `MAX_SAMPLE_LEN`, keyframes, losses, parameter
/// changes, 1-tick and 0-tick RTP steps, gaps past the writer's 120 s bound, clock steps past the stall and
/// age bounds, ticks, and readers of both modes that join, read at random rates and leave. After every step
/// `retained <= W`, and every subscription's stream is well formed for its mode.
fn run_seed(seed: u64, entries: u32, steps: u32) -> u64 {
    let (h, t) = hub_with(entries);
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut readers: Vec<Reader> = Vec::new();
    let mut rtp: u32 = 0;
    let mut pv: u8 = 1;
    let mut first = true;
    let mut key_holes = 0;
    for step in 0..steps {
        let ctx = format!("seed {seed} step {step}");
        // Clock.
        let dt = match rng.below(100) {
            0 => 11_000,
            1 => 31_000,
            2..=9 => 0,
            _ => 40,
        };
        t.fetch_add(dt, Ordering::SeqCst);
        // Frame.
        let key = first || rng.below(12) == 0;
        let len = match rng.below(100) {
            0..=49 => 200 + rng.below(4000) as usize,
            50..=79 => 64 * 1024 + rng.below(512 * 1024) as usize,
            80..=94 => MIB + rng.below(3 * MIB as u64) as usize,
            95..=98 => 8 * MIB - 4096 + rng.below(4000) as usize,
            _ => 8 * MIB + 100,
        };
        let step_rtp = match rng.below(200) {
            0 => 120 * 90_000 + 10,
            1 => 0,
            2..=5 => 1,
            _ => 3600,
        };
        rtp = rtp.wrapping_add(step_rtp);
        let p = if first {
            Some(pv)
        } else {
            match rng.below(300) {
                0 => {
                    pv = pv.wrapping_add(1);
                    Some(pv)
                }
                1..=3 => Some(pv),
                _ => None,
            }
        };
        let disc = !key && rng.below(40) == 0;
        h.publish(frame(key, rtp, len, p, disc));
        first = false;
        assert!(
            h.retained_bytes() <= W,
            "{ctx}: retained {} > W after a publish",
            h.retained_bytes()
        );
        if rng.below(20) == 0 {
            h.tick();
            assert!(h.retained_bytes() <= W, "{ctx}: after tick");
        }
        // Readers.
        if readers.len() < 6 && rng.below(8) == 0 {
            let keyframes = rng.below(2) == 0;
            let mode = if keyframes {
                Mode::Keyframes
            } else {
                Mode::All
            };
            if let Ok(sub) = h.subscribe_mode(mode) {
                readers.push(Reader {
                    sub,
                    keyframes,
                    last: None,
                    ended: None,
                });
            }
        }
        for r in &mut readers {
            let n = match rng.below(10) {
                0..=1 => 0,
                2 => 1,
                _ => 64,
            };
            key_holes += r.read(n, &ctx);
        }
        if !readers.is_empty() && rng.below(25) == 0 {
            let i = rng.below(readers.len() as u64) as usize;
            drop(readers.swap_remove(i));
        }
        readers.retain(|r| r.ended.is_none() || rng.below(3) != 0);
        assert!(h.retained_bytes() <= W, "{ctx}: after reads and leaves");
    }
    key_holes
}

#[test]
fn a_random_workload_keeps_w_and_every_stream_well_formed() {
    for seed in 1..=12u64 {
        run_seed(seed, 4096, 1500);
    }
}

#[test]
fn a_random_workload_at_the_entry_floor_keeps_w_and_every_stream_well_formed() {
    for seed in 100..=108u64 {
        run_seed(seed, 256, 1500);
    }
}

fn drain(s: &mut Subscription) -> Vec<HubItem> {
    let mut v = Vec::new();
    while let Some(i) = s.try_next() {
        let end = matches!(i, HubItem::End(_));
        v.push(i);
        if end {
            break;
        }
    }
    v
}

fn frags(items: &[HubItem]) -> Vec<Arc<HubFragment>> {
    items
        .iter()
        .filter_map(|i| match i {
            HubItem::Fragment(f) => Some(Arc::clone(f)),
            _ => None,
        })
        .collect()
}

fn end_of(items: &[HubItem]) -> Option<LiveEndReason> {
    items.iter().find_map(|i| match i {
        HubItem::End(r) => Some(*r),
        _ => None,
    })
}

/// ADR 0008 section 1 implementation note (3): "the first view a keyframes subscriber receives is `mfhd` 1
/// with `tfdt` 0". The last keyframes subscriber leaves and a new one joins before the next publish: the key
/// writer was never reset (it is reset only by a feed that finds no keyframes subscriber).
#[test]
fn a_keyframes_rejoin_before_the_next_publish_still_starts_its_views_at_mfhd_1() {
    let (h, t) = hub_with(4096);
    let mut rtp = 0;
    h.publish(frame(true, rtp, 1000, Some(1), false));
    let k = h.subscribe_mode(Mode::Keyframes).unwrap();
    for g in 1..=3u32 {
        t.fetch_add(1000, Ordering::SeqCst);
        rtp = g * 90_000;
        h.publish(frame(true, rtp, 1000, None, false));
    }
    drop(k);
    assert_eq!(h.retained_views(), 0, "setup: the leave freed the views");
    let mut k2 = h.subscribe_mode(Mode::Keyframes).unwrap();
    t.fetch_add(1000, Ordering::SeqCst);
    h.publish(frame(true, rtp + 90_000, 1000, None, false));
    let got = frags(&drain(&mut k2));
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].seq(), got[0].tfdt()),
        (1, 0),
        "the first view of a fresh keyframes subscriber"
    );
}

/// ADR 0008 section 1: a key view that would not fit "is not built", and section 3: the key view has "its own
/// mfhd sequence (1, 2, 3, ... per epoch)". A view that is built by the writer and then discarded because it
/// did not fit leaves a hole in the keyframes subscriber's `mfhd` sequence.
#[test]
fn a_key_view_that_is_not_built_leaves_no_mfhd_hole() {
    let (h, t) = hub_with(4096);
    let mut rtp = 0u32;
    h.publish(frame(true, rtp, 4 * MIB, Some(1), false));
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    // Two more GOPs: views 1 (built at the first keyframe after the join) and the rest.
    let mut seen: Vec<u64> = Vec::new();
    for g in 1..=3u32 {
        t.fetch_add(1000, Ordering::SeqCst);
        rtp = g * 90_000;
        // A 4 MiB keyframe then 4 deltas of 2.5 MiB: the GOP holds ~14 MiB once the keyframe is out.
        let kl = if g == 2 { 3 * MIB + MIB / 2 } else { 4 * MIB };
        h.publish(frame(true, rtp, kl, None, false));
        seen.extend(frags(&drain(&mut k)).iter().map(|f| f.seq()));
        for d in 1..=4u32 {
            h.publish(frame(false, rtp + d * 3600, 5 * MIB / 2, None, false));
            seen.extend(frags(&drain(&mut k)).iter().map(|f| f.seq()));
        }
        assert!(h.retained_bytes() <= W);
    }
    t.fetch_add(1000, Ordering::SeqCst);
    h.publish(frame(true, rtp + 90_000, 1000, None, false));
    let items = drain(&mut k);
    seen.extend(frags(&items).iter().map(|f| f.seq()));
    assert_eq!(end_of(&items), None, "setup: the reader kept up");
    assert!(seen.len() >= 2, "setup: views {seen:?}");
    for w in seen.windows(2) {
        assert_eq!(w[1], w[0] + 1, "key mfhd sequence {seen:?}");
    }
}

/// The entry bound with no key view at all: one overrun, one `Restarted` per all-frames reader, `W` holds, and
/// a reader that joins after the overrun is served the next GOP without a second `Restarted`.
#[test]
fn an_entry_bound_overrun_with_no_views_restarts_once_and_the_next_gop_is_served() {
    let (h, t) = hub_with(256);
    h.publish(frame(true, 0, 2000, Some(1), false));
    let mut a = h.subscribe().unwrap();
    for d in 1..300u32 {
        h.publish(frame(false, d * 300, 2000, None, false));
        assert!(h.retained_bytes() <= W);
    }
    assert_eq!(end_of(&drain(&mut a)), Some(LiveEndReason::Restarted));
    assert_eq!(h.retained_views(), 0);
    let mut b = h.subscribe().unwrap();
    t.fetch_add(100, Ordering::SeqCst);
    let base = 300 * 300;
    h.publish(frame(true, base, 2000, None, false));
    for d in 1..10u32 {
        h.publish(frame(false, base + d * 3600, 2000, None, false));
    }
    let items = drain(&mut b);
    assert_eq!(end_of(&items), None, "no second restart");
    let f = frags(&items);
    assert_eq!(f.len(), 9, "the next GOP up to the held frame");
    assert!(f[0].is_sync());
    for w in f.windows(2) {
        assert_eq!(w[1].seq(), w[0].seq() + 1);
        assert_eq!(w[1].tfdt(), w[0].tfdt() + u64::from(w[0].duration()));
    }
}

/// All views but one: the views fill `W` except for one slot, the all-frames window is empty after an overrun,
/// and a held frame larger than what is left must make the views go, never exceed `W`.
#[test]
fn a_view_only_window_gives_way_to_a_held_frame_and_keeps_w() {
    let (h, t) = hub_with(4096);
    h.publish(frame(true, 0, 1000, Some(1), false));
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    let mut rtp = 0;
    // Views of ~1 MiB keyframes, one per second, read promptly.
    for g in 1..=16u32 {
        t.fetch_add(1000, Ordering::SeqCst);
        rtp = g * 90_000;
        h.publish(frame(true, rtp, MIB, None, false));
        let _ = drain(&mut k);
        assert!(h.retained_bytes() <= W);
    }
    // Overrun the current GOP on bytes with deltas, then keep publishing 8 MiB deltas into the empty window.
    for d in 1..=6u32 {
        t.fetch_add(40, Ordering::SeqCst);
        h.publish(frame(false, rtp + d * 3600, 8 * MIB - 100, None, false));
        assert!(
            h.retained_bytes() <= W,
            "delta {d}: retained {} views {} entries {}",
            h.retained_bytes(),
            h.retained_views(),
            h.retained_entries()
        );
    }
    // The keyframes reader read everything it was given: it is not ended, the views it read can go.
    assert_eq!(end_of(&drain(&mut k)), None);
    t.fetch_add(1000, Ordering::SeqCst);
    h.publish(frame(true, rtp + 90_000, 8 * MIB - 100, None, false));
    assert!(h.retained_bytes() <= W);
    let items = drain(&mut k);
    assert_eq!(end_of(&items), None);
}

// ---- the LiveSource port: a pending waiter is woken by every way the wait can end ----

struct Flag(std::sync::atomic::AtomicBool);
impl std::task::Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Polls `fut` once with a waker that records a wake-up.
fn poll_once<F: std::future::Future + Unpin>(
    fut: &mut F,
    flag: &Arc<Flag>,
) -> std::task::Poll<F::Output> {
    let waker = std::task::Waker::from(Arc::clone(flag));
    let mut cx = std::task::Context::from_waker(&waker);
    std::pin::Pin::new(fut).poll(&mut cx)
}

fn pending_then(
    event: impl FnOnce(&Hub, &Arc<AtomicU64>),
    expect: Result<(), wardenlens_core::live::LiveError>,
    mode: Mode,
) {
    use wardenlens_core::live::{LiveSource, Stream};
    let (h, t) = hub_with(4096);
    let src = h.handle();
    let cam = CameraId::new("cam-adv411r2").unwrap();
    let mut wait = Box::pin(LiveSource::subscribe(&src, &cam, Stream::Main, mode));
    let flag = Arc::new(Flag(std::sync::atomic::AtomicBool::new(false)));
    assert!(poll_once(&mut wait, &flag).is_pending(), "no epoch yet");
    let h2 = h.clone();
    event(&h2, &t);
    drop(h2);
    assert!(
        flag.0.load(Ordering::SeqCst),
        "the waiter is woken (no lost wake-up)"
    );
    match poll_once(&mut wait, &flag) {
        std::task::Poll::Ready(r) => {
            let r = r.map(|_| ());
            assert!(expect == r, "got {r:?}, expected {expect:?}");
        }
        std::task::Poll::Pending => panic!("still pending after the event"),
    }
    drop(h);
}

#[test]
fn a_pending_source_wait_is_woken_by_the_first_init_and_by_every_refusal() {
    use wardenlens_core::live::LiveError;
    for mode in [Mode::All, Mode::Keyframes] {
        pending_then(
            |h, _| h.publish(frame(true, 0, 500, Some(1), false)),
            Ok(()),
            mode,
        );
        // A B slice before any init: sticky, the waiter must not sit out `sub_start_secs`.
        pending_then(
            |h, _| {
                let mut d = avcc(false, 64, 0);
                d[5] = 0xa0; // first_mb 0 (1), slice_type ue(1) = B (010)
                h.publish(Frame::new(
                    d,
                    false,
                    0,
                    Timestamp::from_unix_millis(0),
                    Some(params(1)),
                    false,
                ));
            },
            Err(LiveError::BFramesUnsupported),
            mode,
        );
        pending_then(|h, _| h.close(), Err(LiveError::ShuttingDown), mode);
    }
}
