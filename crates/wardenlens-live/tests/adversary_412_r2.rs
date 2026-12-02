//! One test removed by controller ruling #412 r3: dropping a Staged consumes the owed flag (documented contract).
//! Adversary tests, round 2 of PR #439 (ticket #412): the tee on the recorder's thread. Public API only; a
//! constant injected clock and paused tokio time (TEST-5); synthetic frames only.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    reason = "an integration test: unwrap and plain arithmetic are the assertions"
)]

use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::{Frame, H264Params};
use wardenlens_live::{
    FRAME_OVERHEAD_BYTES, HubItem, LiveEndReason, LiveHub, LiveLimits, LiveLimitsInput, LiveTee,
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
        CameraId::new("cam-adv2").unwrap(),
        StreamRole::Main,
        limits(),
        Still,
    )
}

/// A parameter set the muxer accepts; `tag` changes only the PPS tail.
fn params(tag: u8) -> H264Params {
    H264Params::new(
        vec![0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2],
        vec![0x68, 0xce, 0x38, 0x80, tag],
    )
}

fn frame(key: bool, i: u32, len: usize, p: Option<H264Params>, disc: bool) -> Frame {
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
        disc,
    )
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// With no pump (the receiver is gone) every offer is a loss and no charge leaks: the budget is whole after
/// any number of offers, and the recorder's frame is untouched.
#[test]
fn with_the_receiver_gone_every_offer_is_a_loss_and_no_charge_leaks() {
    let (mut t, rx) = new_tee();
    drop(rx);
    for i in 0..1000u32 {
        let f = frame(
            i % 25 == 0,
            i,
            64 * 1024,
            (i == 0).then(|| params(1)),
            false,
        );
        let before = f.clone();
        t.offer(&f);
        assert_eq!(f, before);
        assert_eq!(t.available_bytes(), BUDGET, "frame {i} leaked its charge");
    }
    assert_eq!(t.lost(), 1000);
}

/// Exactly `len + 256` fits; a budget-sized frame repeatedly offered with the pump running never accumulates
/// charges (each is released one frame late), and when the tee is dropped every charge is returned.
#[tokio::test(start_paused = true)]
async fn budget_sized_frames_alternate_and_all_charges_return_on_shutdown() {
    let h = hub();
    let handle = h.handle();
    let (mut t, rx) = new_tee();
    // Half the budget each: exactly two fit (the held-back one and the next).
    let len = BUDGET / 2 - FRAME_OVERHEAD_BYTES;
    let tasks = spawn_producer(rx, h);
    for i in 0..20u32 {
        t.offer(&frame(i == 0, i, len, (i == 0).then(|| params(1)), false));
        tokio::task::yield_now().await;
        assert_eq!(
            t.lost(),
            0,
            "frame {i}: two half-budget frames must fit at once"
        );
        assert_eq!(t.available_bytes(), BUDGET - BUDGET / 2);
    }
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

/// A parameter change the tee had to drop (tee full) still reaches the hub through the carried-forward
/// params: a subscriber that joins after the next keyframe is given the NEW parameter sets.
#[tokio::test(start_paused = true)]
async fn a_dropped_parameter_change_still_reaches_the_hub_via_the_carried_params() {
    let h = hub();
    let handle = h.handle();
    let (mut t, rx) = new_tee();
    // Fill the tee while the pump cannot run (no await on this current-thread runtime).
    t.offer(&frame(true, 0, 1000, Some(params(1)), false));
    let mut i = 1;
    while t.available_bytes() >= MIB + FRAME_OVERHEAD_BYTES {
        t.offer(&frame(false, i, MIB, None, false));
        i += 1;
    }
    assert_eq!(t.lost(), 0);
    // The parameter change is lost to live.
    t.offer(&frame(true, i, MIB, Some(params(2)), false));
    assert_eq!(t.lost(), 1);
    i += 1;
    let tasks = spawn_producer(rx, h.clone());
    tokio::task::yield_now().await;
    // A delta (owed params and the flag) and then a keyframe without params.
    t.offer(&frame(false, i, 500, None, false));
    t.offer(&frame(true, i + 1, 500, None, false));
    t.offer(&frame(false, i + 2, 500, None, false));
    tokio::task::yield_now().await;
    assert_eq!(t.lost(), 1);
    let sub = handle.subscribe().unwrap();
    let init = &sub.init().init_segment;
    assert!(
        contains(init, &[0x68, 0xce, 0x38, 0x80, 2]),
        "the init segment carries the new PPS"
    );
    assert!(!contains(init, &[0x68, 0xce, 0x38, 0x80, 1]));
    drop(sub);
    drop(t);
    drop(h);
    tokio::time::timeout(Duration::from_secs(5), tasks.pump)
        .await
        .unwrap()
        .unwrap();
}

/// Smoke: a hub fed through the tee serves a joiner a fragment (end to end through `spawn_producer`).
#[tokio::test(start_paused = true)]
async fn a_joiner_is_served_through_the_tee() {
    let h = hub();
    let handle = h.handle();
    let (mut t, rx) = new_tee();
    let tasks = spawn_producer(rx, h);
    t.offer(&frame(true, 0, 500, Some(params(1)), false));
    t.offer(&frame(false, 1, 500, None, false));
    t.offer(&frame(false, 2, 500, None, false));
    tokio::task::yield_now().await;
    let mut sub = handle.subscribe().unwrap();
    assert!(matches!(sub.try_next(), Some(HubItem::Fragment(_))));
    drop(t);
    tokio::time::timeout(Duration::from_secs(5), tasks.pump)
        .await
        .unwrap()
        .unwrap();
}
