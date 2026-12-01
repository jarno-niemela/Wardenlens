//! Round-2 adversary tests for the shared live window (PR #415, ticket #403, ADR 0008 section 1). Public API
//! only; the injected clock only (TEST-5). The only real time is a generous hang guard (`recv_timeout`).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::panic,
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
/// 100 ms frames at 90 kHz.
const FRAME_TICKS: u32 = 9000;

#[derive(Default)]
struct Fake(AtomicU64);

struct Shared(Arc<Fake>);

impl MonotonicClock for Shared {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.0.load(Ordering::SeqCst))
    }
}

type Hub = LiveHub<Shared>;

/// The ADR defaults, except `W` at its floor.
fn hub() -> (Hub, Arc<Fake>) {
    let l = LiveLimits::new(LiveLimitsInput {
        window_bytes: u64::try_from(W).unwrap(),
        ..LiveLimitsInput::default()
    })
    .unwrap();
    let c = Arc::new(Fake::default());
    (
        LiveHub::new(
            CameraId::new("cam-adv403r2").unwrap(),
            StreamRole::Main,
            l,
            Shared(Arc::clone(&c)),
        ),
        c,
    )
}

/// An AVCC access unit of 100 bytes (one IDR or P slice NAL unit).
fn avcc(key: bool) -> Vec<u8> {
    let mut v = Vec::with_capacity(100);
    v.extend_from_slice(&96u32.to_be_bytes());
    v.extend_from_slice(&[if key { 0x65 } else { 0x41 }, if key { 0x88 } else { 0xc0 }]);
    v.resize(100, 0);
    v
}

fn params(tag: u8) -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80, tag],
    )
}

/// A frame; `None` params are none (ingest sends them once). The tests start with `first`.
fn frame(key: bool, rtp: u32, p: Option<H264Params>, disc: bool) -> Frame {
    Frame::new(avcc(key), key, rtp, Timestamp::from_unix_millis(0), p, disc)
}

fn at(h: &Hub, c: &Fake, ms: u64, f: Frame) {
    c.0.store(ms, Ordering::SeqCst);
    h.publish(f);
}

/// Reads until `want` frames were delivered in total or nothing is ready; returns the end reason if one came.
fn read_to(s: &mut Subscription, got: &mut u64, want: u64) -> Option<LiveEndReason> {
    while *got < want {
        match s.try_next()? {
            HubItem::Fragment(_) => *got += 1,
            HubItem::End(r) => return Some(r),
            _ => {}
        }
    }
    None
}

// ---- lag rule (b) persistence versus rule (a) and the time target, under the ADR defaults ----

/// Feeds 100 ms frames with a keyframe every `gop` frames and a reader that takes 90 % of them; returns the
/// injected time at which the reader ended `Lagged`.
fn ninety_percent_reader_ends_at(gop: u32) -> u64 {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    let mut got = 0u64;
    for i in 1..1000u32 {
        let ms = u64::from(i) * 100;
        at(
            &h,
            &c,
            ms,
            frame(i % gop == 0, i * FRAME_TICKS, None, false),
        );
        h.tick();
        let want = u64::from(i + 1) * 9 / 10;
        if let Some(r) = read_to(&mut s, &mut got, want) {
            assert_eq!(r, LiveEndReason::Lagged);
            return ms;
        }
    }
    panic!("the 90 % reader never ended");
}

/// ADR 0008 section 11(b): "a reader at 90 % of the media rate ends `lagged` after
/// `10 x max(3 s, GOP) + live.lag_persist_secs` of wall time (38 s for a 3.5 s GOP)".
#[test]
fn a_90_percent_reader_ends_lagged_at_the_adr_bound_for_a_3_5_s_gop() {
    let t = ninety_percent_reader_ends_at(35);
    assert!(
        (38_000..=39_000).contains(&t),
        "ended at {t} ms, the ADR says 38 s"
    );
}

// ---- the stall rule on join (round-2 change) ----

/// A join after the stall bound ends the epoch for the readers already there (`SourceLost`), and a reader
/// parked in `next()` is woken by it (no lost wake-up: nothing else will publish or tick).
#[test]
fn a_join_that_ends_a_stalled_epoch_wakes_a_parked_reader_with_source_lost() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, frame(false, 3600, None, false));
    assert!(matches!(s.try_next(), Some(HubItem::Fragment(_))));
    let (parked_tx, parked_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        parked_tx.send(()).unwrap();
        let item = rt.block_on(s.next());
        tx.send(item).unwrap();
    });
    parked_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    c.0.store(10_041, Ordering::SeqCst);
    // The join ends the stalled epoch (it has no init to take, changed in #411) and wakes the reader.
    assert!(h.subscribe().is_err());
    let item = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the parked reader was not woken by the join that ended its epoch");
    t.join().unwrap();
    assert!(
        matches!(item, HubItem::End(LiveEndReason::SourceLost)),
        "{item:?}"
    );
}

/// A join exactly at the stall bound ends nothing; the existing reader keeps its epoch.
#[test]
fn a_join_exactly_at_the_stall_bound_keeps_the_epoch_for_existing_readers() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, frame(false, FRAME_TICKS, None, false));
    assert!(matches!(s.try_next(), Some(HubItem::Fragment(_))));
    c.0.store(10_040, Ordering::SeqCst);
    let _j = h.subscribe().unwrap();
    assert_eq!(h.epoch(), 0);
    assert!(s.try_next().is_none());
    at(&h, &c, 10_040, frame(false, 2 * FRAME_TICKS, None, false));
    assert!(matches!(s.try_next(), Some(HubItem::Fragment(_))));
}

// ---- over time ----

/// Ten minutes of 25 fps with 1 s GOPs, a loss every 7 s and a tick every second: a reader that keeps up
/// is never ended, what it is handed has no hole and no time jump (a loss is spanned by the held fragment),
/// and the window stays near its time target (3 s before the current GOP plus that GOP), far below `W`,
/// with no drift.
#[test]
fn ten_minutes_of_live_traffic_keep_a_live_reader_open_and_the_window_at_its_target() {
    let (h, c) = hub();
    at(&h, &c, 0, frame(true, 0, Some(params(1)), false));
    let mut s = h.subscribe().unwrap();
    let mut last: Option<(u64, u64, u32)> = None;
    let mut max_entries = 0usize;
    for i in 1..15_000u32 {
        let ms = u64::from(i) * 40;
        let disc = i % 175 == 3;
        at(&h, &c, ms, frame(i % 25 == 0, i * 3600, None, disc));
        if i % 25 == 1 {
            h.tick();
        }
        max_entries = max_entries.max(h.retained_entries());
        assert!(h.retained_bytes() <= W);
        while let Some(item) = s.try_next() {
            match item {
                HubItem::Fragment(f) => {
                    if let Some((seq, tfdt, dur)) = last {
                        assert_eq!(f.seq(), seq + 1, "frame {i}: a hole");
                        assert_eq!(f.tfdt(), tfdt + u64::from(dur), "frame {i}: a time jump");
                    }
                    last = Some((f.seq(), f.tfdt(), f.duration()));
                }
                HubItem::End(r) => panic!("frame {i}: a live reader ended {r:?}"),
                _ => {}
            }
        }
    }
    assert!(
        max_entries <= 5 * 25,
        "the window grew to {max_entries} entries"
    );
}
