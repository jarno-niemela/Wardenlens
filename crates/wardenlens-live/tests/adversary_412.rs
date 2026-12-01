//! PORTED under controller ruling #412 r2: the only change from the adversary's original is that `forward`
//! (removed with the forwarder hop) is replaced by a recorder loop using `LiveTee::offer` in the last test.
//! Every other line is byte-identical.
//! Adversary tests for PR #439 (ticket #412): the byte-budgeted tee, its pump and the forwarder.
//! Public API only; a constant injected clock and paused tokio time (TEST-5); synthetic frames only.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    reason = "an integration test: unwrap and plain arithmetic are the assertions"
)]

use tokio::sync::mpsc;
use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{
    FRAME_OVERHEAD_BYTES, LiveEndReason, LiveHub, LiveLimits, LiveLimitsInput, LiveTee,
    TeeReceiver, spawn_producer, tee,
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

fn new_tee() -> (LiveTee, TeeReceiver) {
    tee(&limits())
}

fn hub() -> LiveHub<Still> {
    LiveHub::new(
        CameraId::new("cam-adv").unwrap(),
        StreamRole::Main,
        limits(),
        Still,
    )
}

fn params(tag: u8) -> H264Params {
    H264Params::new(vec![0x67, 0x42, 0, 0x1e, tag], vec![0x68, 0xce, tag])
}

fn frame(key: bool, i: u32, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
    let mut data = Vec::with_capacity(len);
    let nal = u32::try_from(len.saturating_sub(4)).unwrap();
    data.extend_from_slice(&nal.to_be_bytes());
    data.push(if key { 0x65 } else { 0x41 });
    data.resize(len.max(5), 0);
    Frame::new(
        data,
        key,
        i * 3600,
        Timestamp::from_unix_millis(1_700_000_000_000),
        p,
        disc,
    )
}

fn offer(t: &mut LiveTee, f: &Frame) -> bool {
    match t.stage(f) {
        Some(s) => {
            t.deliver(s);
            true
        }
        None => false,
    }
}

/// An oversize frame (charge over the whole budget) is a loss that charges nothing; the next frame
/// is delivered flagged and with the oversize frame's parameter sets.
#[test]
fn an_oversize_frame_is_a_loss_that_charges_nothing_and_flags_the_next() {
    let (mut t, _rx) = new_tee();
    assert!(
        t.stage(&frame(true, 0, BUDGET, Some(params(7)), false))
            .is_none()
    );
    assert_eq!(t.available_bytes(), BUDGET);
    assert_eq!(t.lost(), 1);
    let s = t.stage(&frame(false, 1, 100, None, false)).unwrap();
    assert!(s.frame().discontinuity);
    assert_eq!(s.frame().params, Some(params(7)));
    drop(s);
    assert_eq!(t.available_bytes(), BUDGET);
    let s = t.stage(&frame(false, 2, 100, None, false)).unwrap();
    assert!(!s.frame().discontinuity, "the flag is owed once only");
    assert_eq!(s.frame().params, None, "the params are owed once only");
}

/// Losses in a row (charge, then closed pump, then charge again) owe one flag and the newest params.
#[test]
fn mixed_loss_paths_owe_one_flag_and_the_newest_params() {
    let (mut t, rx) = new_tee();
    let big = t.stage(&frame(true, 0, BUDGET - FRAME_OVERHEAD_BYTES, None, false));
    assert!(big.is_some());
    assert!(!offer(&mut t, &frame(false, 1, 10, Some(params(1)), false)));
    drop(big);
    drop(rx);
    // Staged (charged), then lost because the pump is gone.
    assert!(offer(&mut t, &frame(false, 2, 10, Some(params(2)), false)));
    assert!(offer(&mut t, &frame(false, 3, 10, None, false)));
    assert_eq!(t.lost(), 3);
    assert_eq!(t.available_bytes(), BUDGET, "a closed pump keeps no charge");
    let s = t.stage(&frame(false, 4, 10, None, false)).unwrap();
    assert!(s.frame().discontinuity);
    assert_eq!(s.frame().params, Some(params(2)));
}

/// Aborting the pump (cancellation) releases the held-back charge and every queued charge.
#[tokio::test(start_paused = true)]
async fn an_aborted_pump_releases_every_charge() {
    let (mut t, rx) = new_tee();
    let h = hub();
    let handle = h.handle();
    let tasks = spawn_producer(rx, h);
    assert!(offer(&mut t, &frame(true, 0, 1000, Some(params(1)), false)));
    tokio::task::yield_now().await;
    for i in 1..20 {
        assert!(offer(&mut t, &frame(false, i, 1000, None, false)));
    }
    assert!(t.available_bytes() < BUDGET);
    tasks.pump.abort();
    let _ = tasks.pump.await;
    assert_eq!(t.available_bytes(), BUDGET, "no charge leaks on abort");
    assert_eq!(handle.closed_reason(), Some(LiveEndReason::SourceLost));
    tasks.ticks.abort();
    let _ = tasks.ticks.await;
}

/// Over a long run with varied sizes, after the pump drains, exactly the last published frame is
/// charged (the held-back one), never more and never less.
#[tokio::test(start_paused = true)]
async fn over_many_frames_only_the_held_back_frame_stays_charged() {
    let (mut t, rx) = new_tee();
    let h = hub();
    let tasks = spawn_producer(rx, h);
    let mut last = 0;
    for i in 0..2000u32 {
        let len = 1 + (i as usize * 7919) % 300_000;
        let f = frame(i % 50 == 0, i, len, (i == 0).then(|| params(1)), false);
        assert!(offer(&mut t, &f), "frame {i} was lost");
        last = f.data.len() + FRAME_OVERHEAD_BYTES;
        if i % 3 == 0 {
            tokio::task::yield_now().await;
            assert_eq!(t.available_bytes(), BUDGET - last, "after frame {i}");
        }
    }
    tokio::task::yield_now().await;
    assert_eq!(t.available_bytes(), BUDGET - last);
    assert_eq!(t.lost(), 0);
    drop(t);
    tasks.pump.await.unwrap();
    tasks.ticks.await.unwrap();
}

/// Two maximum frames (8 MiB) must be chargeable together at the 18 MiB floor (ADR 0008 section 1:
/// the held-back one and the next one), so a stream of maximum frames is never lost to the tee.
#[tokio::test(start_paused = true)]
async fn maximum_frames_back_to_back_are_never_lost_at_the_budget_floor() {
    let (mut t, rx) = new_tee();
    let tasks = spawn_producer(rx, hub());
    for i in 0..10u32 {
        let f = frame(true, i, 8 * MIB, (i == 0).then(|| params(1)), false);
        assert!(offer(&mut t, &f), "maximum frame {i} was lost");
        tokio::task::yield_now().await;
    }
    assert_eq!(t.lost(), 0);
    drop(t);
    tasks.pump.await.unwrap();
    tasks.ticks.await.unwrap();
}

/// With live off (`None`) and with a closed pump, the recorder still receives every frame, in order,
/// unchanged (no flag or params leak from the tee into the recorder's frames).
#[tokio::test(start_paused = true)]
async fn the_recorder_gets_the_original_frames_whatever_the_tee_does() {
    for live in [false, true] {
        let (src_tx, src_rx) = mpsc::channel(4);
        let (rec_tx, mut rec_rx) = mpsc::channel(4);
        let teed = live.then(|| {
            let (mut t, rx) = new_tee();
            // Make the tee lose every frame afterwards, and owe params and a flag.
            drop(rx);
            assert!(offer(&mut t, &frame(false, 0, 10, Some(params(9)), false)));
            assert_eq!(t.lost(), 1);
            t
        });
        // Ported from `forward` to a recorder loop using `offer` (controller ruling #412 r2): the recorder
        // receives each frame, in order, after the tee was offered a copy; the tee never touches the original.
        let mut teed = teed;
        let mut src_rx = src_rx;
        let sent: Vec<Frame> = (0..50u32)
            .map(|i| frame(i % 10 == 0, i, 100 + i as usize, None, false))
            .collect();
        let feeder = {
            let sent = sent.clone();
            tokio::spawn(async move {
                for f in sent {
                    src_tx.send(f).await.unwrap();
                }
            })
        };
        let recorder = tokio::spawn(async move {
            while let Some(f) = src_rx.recv().await {
                if let Some(t) = &mut teed {
                    t.offer(&f);
                }
                rec_tx.send(f).await.unwrap();
            }
        });
        let mut got = Vec::new();
        while let Some(f) = rec_rx.recv().await {
            got.push(f);
        }
        feeder.await.unwrap();
        recorder.await.unwrap();
        assert_eq!(got, sent, "live = {live}");
    }
}
