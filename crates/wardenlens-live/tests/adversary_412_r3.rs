//! Adversary tests, round 3 of PR #439 (ticket #412): what `end_live` does past the shutdown deadline, namely
//! abort the pump and the ticker, seen through the public API. Paused tokio time and a constant injected clock
//! (TEST-5); synthetic frames only.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    reason = "an integration test: unwrap and plain arithmetic are the assertions"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{
    FRAME_OVERHEAD_BYTES, HubItem, LiveEndReason, LiveHub, LiveLimits, LiveLimitsInput,
    spawn_producer, tee,
};

const MIB: usize = 1024 * 1024;
const BUDGET: usize = 18 * MIB;

struct Still;
impl MonotonicClock for Still {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(0)
    }
}

fn limits() -> LiveLimits {
    LiveLimits::new(LiveLimitsInput {
        tee_bytes: BUDGET as u64,
        ..LiveLimitsInput::default()
    })
    .unwrap()
}

/// A clock the test moves by hand.
struct Manual(Arc<AtomicU64>);
impl MonotonicClock for Manual {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.load(Ordering::SeqCst))
    }
}

fn hub() -> LiveHub<Still> {
    LiveHub::new(
        CameraId::new("cam-adv3").unwrap(),
        StreamRole::Main,
        limits(),
        Still,
    )
}

fn params(tag: u8) -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80, tag],
    )
}

fn frame(key: bool, i: u32, len: usize, p: Option<H264Params>) -> Frame {
    let len = len.max(5);
    let mut data = Vec::with_capacity(len);
    let nal = u32::try_from(len - 4).unwrap();
    data.extend_from_slice(&nal.to_be_bytes());
    data.push(if key { 0x65 } else { 0x41 });
    data.resize(len, 0);
    Frame::new(
        data,
        key,
        i * 3600,
        Timestamp::from_unix_millis(1_700_000_000_000),
        p,
        false,
    )
}

/// Lets the runtime run every ready task (aborts are processed on the next poll).
async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

/// The recorder overran the deadline and still owns the tee: `end_live` aborts the pump. Every charge (the
/// held-back frame's and every frame still queued in the tee channel) must come back, the hub must close as
/// `SourceLost`, and the still-running recorder must keep getting its frames untouched, each a live loss.
#[tokio::test(start_paused = true)]
async fn aborting_the_pump_returns_every_charge_and_closes_the_hub() {
    let h = hub();
    let handle = h.handle();
    let (mut t, rx) = tee(&limits());
    let tasks = spawn_producer(rx, h);
    // One frame published and held back by the pump.
    t.offer(&frame(true, 0, MIB, Some(params(1))));
    settle().await;
    assert_eq!(t.available_bytes(), BUDGET - MIB - FRAME_OVERHEAD_BYTES);
    // More queued without the pump running.
    for i in 1..6u32 {
        t.offer(&frame(false, i, MIB, None));
    }
    assert_eq!(t.lost(), 0);
    assert!(t.available_bytes() < BUDGET - 5 * MIB);
    // end_live, past the deadline: abort both.
    tasks.pump.abort();
    tasks.ticks.abort();
    settle().await;
    assert_eq!(
        t.available_bytes(),
        BUDGET,
        "an aborted pump left charges behind"
    );
    assert_eq!(handle.closed_reason(), Some(LiveEndReason::SourceLost));
    // The recorder keeps running: offers are losses, the frame is untouched, nothing leaks.
    for i in 6..50u32 {
        let f = frame(i % 10 == 0, i, 64 * 1024, (i == 10).then(|| params(2)));
        let before = f.clone();
        t.offer(&f);
        assert_eq!(f, before);
        assert_eq!(t.available_bytes(), BUDGET);
    }
    assert_eq!(t.lost(), 44);
}

/// Aborting the pump before it was ever polled (a stop right after start) still drops its hub: the hub must
/// close rather than stay open with no producer, and the ticker must not be the only thing that ends it.
#[tokio::test(start_paused = true)]
async fn aborting_an_unpolled_pump_closes_the_hub() {
    let h = hub();
    let handle = h.handle();
    let (mut t, rx) = tee(&limits());
    let tasks = spawn_producer(rx, h);
    tasks.pump.abort();
    tasks.ticks.abort();
    settle().await;
    assert_eq!(handle.closed_reason(), Some(LiveEndReason::SourceLost));
    t.offer(&frame(true, 0, 1000, Some(params(1))));
    assert_eq!(t.lost(), 1);
    assert_eq!(t.available_bytes(), BUDGET);
}

/// `end_live` aborts the ticker in every case. Aborting it first, while the pump still runs, must not stop
/// the pump from draining and, once the tee is dropped, closing the hub.
#[tokio::test(start_paused = true)]
async fn aborting_the_ticker_first_does_not_stop_the_pump() {
    let h = hub();
    let handle = h.handle();
    let (mut t, rx) = tee(&limits());
    let tasks = spawn_producer(rx, h);
    tasks.ticks.abort();
    settle().await;
    for i in 0..10u32 {
        t.offer(&frame(i == 0, i, 4096, (i == 0).then(|| params(1))));
        settle().await;
    }
    assert_eq!(t.lost(), 0);
    let sub = handle.subscribe().unwrap();
    drop(sub);
    drop(t);
    tokio::time::timeout(Duration::from_secs(5), tasks.pump)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(handle.closed_reason(), Some(LiveEndReason::SourceLost));
}

/// A quiet source with the pump alive (the recorder thread is blocked, so the tee is neither fed nor dropped)
/// is ended for its subscriber as `SourceLost` by the spawned ticker alone, with no real sleep; afterwards
/// the recorder's offers resume without leaking charges, and dropping the tee ends the pump and the ticker.
#[tokio::test(start_paused = true)]
async fn a_quiet_source_is_ended_by_the_ticker_while_the_recorder_still_holds_the_tee() {
    let ms = Arc::new(AtomicU64::new(1000));
    let h = LiveHub::new(
        CameraId::new("cam-adv3q").unwrap(),
        StreamRole::Main,
        limits(),
        Manual(Arc::clone(&ms)),
    );
    let handle = h.handle();
    let (mut t, rx) = tee(&limits());
    let tasks = spawn_producer(rx, h);
    for i in 0..3u32 {
        t.offer(&frame(i == 0, i, 1000, (i == 0).then(|| params(1))));
        settle().await;
    }
    let mut sub = handle.subscribe().unwrap();
    ms.fetch_add(120_000, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(3)).await;
    settle().await;
    let mut ended = None;
    while let Some(item) = sub.try_next() {
        if let HubItem::End(r) = item {
            ended = Some(r);
            break;
        }
    }
    assert_eq!(
        ended,
        Some(LiveEndReason::SourceLost),
        "the ticker never ended the quiet source"
    );
    drop(sub);
    for i in 3..200u32 {
        t.offer(&frame(i % 25 == 0, i, MIB, None));
        settle().await;
    }
    assert!(t.available_bytes() >= BUDGET - 2 * (MIB + FRAME_OVERHEAD_BYTES));
    drop(t);
    tokio::time::timeout(Duration::from_secs(5), tasks.pump)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), tasks.ticks)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(handle.closed_reason(), Some(LiveEndReason::SourceLost));
}
