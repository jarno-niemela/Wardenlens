//! Adversary tests for PR #425 (ticket #411): fragments in the shared window, the key view and `W`.
//! Public API only; the injected clock only (TEST-5), held constant so no timer rule fires.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::similar_names,
    reason = "an integration test: unwrap and plain arithmetic are the assertions"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::live::Mode;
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
type Hub = LiveHub<Shared>;

/// `W` at its floor and the entry bound at its floor; every other value is the ADR default.
fn hub() -> Hub {
    let l = LiveLimits::new(LiveLimitsInput {
        window_bytes: u64::try_from(W).unwrap(),
        window_max_entries: 256,
        ..LiveLimitsInput::default()
    })
    .unwrap();
    let c = Arc::new(Fake(AtomicU64::new(1000)));
    LiveHub::new(
        CameraId::new("cam-adv411").unwrap(),
        StreamRole::Main,
        l,
        Shared(c),
    )
}

fn params() -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80],
    )
}

fn avcc(key: bool, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&u32::try_from(len - 4).unwrap().to_be_bytes());
    v.extend_from_slice(&[if key { 0x65 } else { 0x41 }, if key { 0x88 } else { 0xc0 }]);
    v.resize(len, 0);
    v
}

fn frame(key: bool, rtp: u32, len: usize, p: bool) -> Frame {
    Frame::new(
        avcc(key, len),
        key,
        rtp,
        Timestamp::from_unix_millis(0),
        p.then(params),
        false,
    )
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

fn ended(items: &[HubItem]) -> Option<LiveEndReason> {
    items.iter().find_map(|i| match i {
        HubItem::End(r) => Some(*r),
        _ => None,
    })
}

/// 20 one-second GOPs of a 1 MiB keyframe and nine 1 KiB deltas. The time target keeps about 4 GOPs of
/// `frames`; the key views keep growing until they meet `W`. Returns the next RTP timestamp.
fn fill_views(h: &Hub, k: &mut Option<&mut Subscription>) -> u32 {
    let mut rtp = 0u32;
    for g in 0..20u32 {
        rtp = g * 90_000;
        h.publish(frame(true, rtp, MIB, g == 0));
        for d in 1..10u32 {
            h.publish(frame(false, rtp + d * 9000, 1024, false));
        }
        if let Some(k) = k.as_mut() {
            let got = drain(k);
            assert_eq!(ended(&got), None, "the keyframes reader keeps up");
        }
        assert!(h.retained_bytes() <= W);
    }
    rtp + 90_000
}

/// After an entry-bound overrun the all-frames window is empty while the key views still hold most of `W`.
/// ADR 0008 section 1: "The current GOP takes precedence over a key view" and a key view "never evicts the
/// current GOP"; the crate's own rule: "the oldest views make room for it before it is declared an overrun".
/// A 7 MiB keyframe fits once old views go, so an all-frames joiner waiting for it must not be `restarted`
/// while the 7 MiB key view of that very keyframe is built.
#[test]
fn after_an_overrun_the_next_keyframe_is_not_overrun_by_key_views_that_could_make_room() {
    let h = hub();
    h.publish(frame(true, 0, 1024, true));
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    let mut rtp = fill_views(&h, &mut Some(&mut k));
    assert!(
        h.retained_views() >= 10,
        "setup: the views hold most of W ({} views)",
        h.retained_views()
    );
    // An entry-bound overrun: one GOP of 300 small frames.
    h.publish(frame(true, rtp, 1024, false));
    for d in 1..300u32 {
        h.publish(frame(false, rtp + d * 300, 1024, false));
    }
    rtp += 300 * 300;
    assert_eq!(h.retained_entries(), 0, "setup: the GOP overran");
    let _ = drain(&mut k);
    let views_before = h.retained_views();
    // A fresh all-frames joiner waits for the next keyframe.
    let mut a = h.subscribe().unwrap();
    h.publish(frame(true, rtp, 7 * MIB, false));
    h.publish(frame(false, rtp + 3600, 1024, false));
    assert!(h.retained_bytes() <= W);
    let got = drain(&mut a);
    assert_eq!(
        ended(&got),
        None,
        "the all-frames joiner was restarted although {views_before} views could make room (views now {}, entries {})",
        h.retained_views(),
        h.retained_entries()
    );
    assert!(
        got.iter()
            .any(|i| matches!(i, HubItem::Fragment(f) if f.is_sync())),
        "the joiner got the keyframe"
    );
}

/// `W` is a hard cap on retained bytes after every push (ADR 0008 section 1 and section 11 (c)). A keyframes
/// subscription that ended `lagged` but is not yet dropped keeps the views retained while no view is pushed
/// any more; an overrun then charges the held keyframe on top of them.
#[test]
fn retained_bytes_stay_within_w_after_every_push_with_an_ended_keyframes_reader() {
    let h = hub();
    h.publish(frame(true, 0, 1024, true));
    // A keyframes reader that never reads: the first view it should read is evicted, it ends `lagged`.
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    let mut rtp = fill_views(&h, &mut None);
    assert!(
        matches!(k.try_next(), Some(HubItem::End(LiveEndReason::Lagged))),
        "setup: the reader fell off the view deque"
    );
    assert!(
        h.retained_views() >= 10,
        "setup: {} views",
        h.retained_views()
    );
    // Entry-bound overrun, then GOPs with a 7 MiB keyframe.
    h.publish(frame(true, rtp, 1024, false));
    for d in 1..300u32 {
        h.publish(frame(false, rtp + d * 300, 1024, false));
        assert!(h.retained_bytes() <= W);
    }
    rtp += 300 * 300;
    for g in 0..3u32 {
        let base = rtp + g * 90_000;
        h.publish(frame(true, base, 7 * MIB, false));
        assert!(
            h.retained_bytes() <= W,
            "GOP {g}: {} bytes retained, W = {W} (views {}, entries {})",
            h.retained_bytes(),
            h.retained_views(),
            h.retained_entries()
        );
        for d in 1..5u32 {
            h.publish(frame(false, base + d * 9000, 1024, false));
            assert!(
                h.retained_bytes() <= W,
                "GOP {g} frame {d}: {} bytes retained, W = {W}",
                h.retained_bytes()
            );
        }
    }
    drop(k);
}

/// The same hard cap with a keyframes reader that keeps up and no misuse: a GOP that reaches the entry bound
/// on a large delta is an overrun, and the held delta is charged on top of the key views, which the entry
/// branch of the eviction never lets go. No view is pushed for a delta, so nothing trims them afterwards.
#[test]
fn retained_bytes_stay_within_w_when_a_large_delta_meets_the_entry_bound_with_a_live_keyframes_reader()
 {
    for small in 250..262u32 {
        let h = hub();
        h.publish(frame(true, 0, 1024, true));
        let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
        let rtp = fill_views(&h, &mut Some(&mut k));
        h.publish(frame(true, rtp, 1024, false));
        for d in 1..=small {
            h.publish(frame(false, rtp + d * 300, 1024, false));
        }
        h.publish(frame(false, rtp + (small + 1) * 300, 7 * MIB, false));
        assert!(
            h.retained_bytes() <= W,
            "{small} small deltas: {} bytes retained, W = {W} (views {}, entries {})",
            h.retained_bytes(),
            h.retained_views(),
            h.retained_entries()
        );
        assert_eq!(ended(&drain(&mut k)), None, "the keyframes reader stays");
    }
}

// ---- the LiveSource port: a waiting joiner is answered by every way the wait can end ----

async fn poll_once<F: std::future::Future + Unpin>(f: &mut F) -> Option<F::Output> {
    std::future::poll_fn(|cx| match std::pin::Pin::new(&mut *f).poll(cx) {
        std::task::Poll::Ready(v) => std::task::Poll::Ready(Some(v)),
        std::task::Poll::Pending => std::task::Poll::Ready(None),
    })
    .await
}

fn b_frame(rtp: u32) -> Frame {
    let mut data = avcc(false, 100);
    data[5] = 0xa0;
    Frame::new(
        data,
        false,
        rtp,
        Timestamp::from_unix_millis(0),
        None,
        false,
    )
}

#[tokio::test]
async fn a_joiner_waiting_for_the_first_init_is_answered_by_a_b_slice_a_close_and_a_vanished_source()
 {
    use wardenlens_core::live::{LiveError, LiveSource, Stream};
    for how in 0..4 {
        let h = hub();
        let src = h.handle();
        let id = CameraId::new("cam-adv411").unwrap();
        let mut wait = Box::pin(LiveSource::subscribe(&src, &id, Stream::Main, Mode::All));
        assert!(poll_once(&mut wait).await.is_none(), "pending: no epoch");
        // A frame without params before the first init is refused: still waiting.
        h.publish(frame(true, 0, 100, false));
        assert!(poll_once(&mut wait).await.is_none(), "the init gate holds");
        let want = match how {
            0 => {
                h.publish(b_frame(3600));
                Some(LiveError::BFramesUnsupported)
            }
            1 => {
                h.close();
                Some(LiveError::ShuttingDown)
            }
            2 => {
                drop(h);
                Some(LiveError::SourceUnavailable)
            }
            _ => {
                h.publish(frame(true, 7200, 100, true));
                None
            }
        };
        let got = poll_once(&mut wait).await;
        match got {
            Some(Err(e)) => assert_eq!(Some(e), want, "case {how}"),
            Some(Ok(s)) => {
                assert_eq!(want, None, "case {how}");
                assert_eq!(&s.init().init_segment[4..8], b"ftyp");
            }
            None => panic!("case {how}: the waiting joiner was not woken"),
        }
    }
}

// ---- a randomised stream against the per-subscription invariants ----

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

/// A frame whose payload carries its publish index, so a fragment's access unit can be traced back.
fn tagged(key: bool, rtp: u32, len: usize, p: Option<H264Params>, disc: bool, tag: u64) -> Frame {
    let mut d = avcc(key, len.max(16));
    d[6..14].copy_from_slice(&tag.to_be_bytes());
    Frame::new(d, key, rtp, Timestamp::from_unix_millis(0), p, disc)
}

#[derive(Default)]
struct Track {
    last: Option<(u64, u64, u32, u64)>, // seq, tfdt, duration, tag
}

/// Within one subscription (one init): the first fragment is a keyframe, `seq` rises by one, the next `tfdt`
/// is the previous `tfdt` + duration (no hole: the fragment before a loss spans it), the bare access unit is
/// exactly a published frame's, and frames come in publish order.
fn check(t: &mut Track, f: &wardenlens_live::HubFragment, keyframes: bool, ctx: &str) {
    let au = f.au();
    let tag = u64::from_be_bytes(au[6..14].try_into().unwrap());
    assert_eq!(&f.bytes()[4..8], b"moof", "{ctx}");
    match t.last {
        None => assert!(f.is_sync(), "{ctx}: a subscription starts at a keyframe"),
        Some((s, tf, d, tg)) => {
            if keyframes {
                assert!(f.seq() > s && f.tfdt() > tf, "{ctx}: key view order");
            } else {
                assert_eq!(f.seq(), s + 1, "{ctx}: seq hole");
                assert_eq!(f.tfdt(), tf + u64::from(d), "{ctx}: tfdt jump");
            }
            assert!(tag > tg, "{ctx}: publish order");
        }
    }
    t.last = Some((f.seq(), f.tfdt(), f.duration(), tag));
}

#[test]
fn a_randomised_stream_keeps_every_subscription_gapless_and_byte_traceable() {
    for seed in 1..=12u64 {
        let h = hub();
        let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut rtp = 0u32;
        let mut subs: Vec<(Option<Subscription>, Track, bool)> = (0..4)
            .map(|i| (None, Track::default(), i % 2 == 1))
            .collect();
        let mut tag_p = 1u8;
        let mut lost = std::collections::BTreeSet::new();
        for n in 0..3000u64 {
            let roll = r.below(100);
            let key = n == 0 || roll < 8;
            rtp = rtp.wrapping_add(if roll == 99 { 50 * 90_000 } else { 3600 });
            let len = match r.below(50) {
                0 => 1 + r.below(2 * MIB as u64) as usize,
                _ => 16 + r.below(4000) as usize,
            };
            let disc = !key && r.below(40) == 0;
            let p = if n == 0 || (key && r.below(30) == 0) {
                if n > 0 && r.below(2) == 0 {
                    tag_p = tag_p.wrapping_add(1);
                }
                Some(H264Params::new(
                    vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
                    vec![0x68, 0xce, 0x38, 0x80, tag_p],
                ))
            } else {
                None
            };
            if disc {
                lost.insert(n);
            }
            h.publish(tagged(key, rtp, len, p, disc, n));
            assert!(h.retained_bytes() <= W, "seed {seed} frame {n}");
            for (i, (s, t, kf)) in subs.iter_mut().enumerate() {
                if s.is_none() {
                    let mode = if *kf { Mode::Keyframes } else { Mode::All };
                    if let Ok(new) = h.subscribe_mode(mode) {
                        *s = Some(new);
                        *t = Track::default();
                    }
                }
                let Some(sub) = s.as_mut() else { continue };
                let mut end = false;
                for item in drain(sub) {
                    match item {
                        HubItem::Fragment(f) => {
                            let tag = u64::from_be_bytes(f.au()[6..14].try_into().unwrap());
                            assert!(
                                !lost.contains(&tag),
                                "seed {seed}: a delta after a loss was delivered"
                            );
                            check(t, &f, *kf, &format!("seed {seed} frame {n} sub {i}"));
                        }
                        _ => end = true,
                    }
                }
                if end {
                    *s = None;
                }
            }
        }
    }
}
