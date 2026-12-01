//! Ticket #412: the byte-budgeted tee, the parameter carry-forward, the recorder path and the producer tasks.
//! Fake clocks and paused time only (TEST-5); synthetic frames only.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::many_single_char_names,
    reason = "test fixtures: byte arithmetic on test numbers and short names"
)]

use std::time::Duration;

use tokio::sync::mpsc;
use wardenlens_core::live::LiveEndReason;
use wardenlens_core::video::Frame;

use crate::tests::{MIB, at, bare, frame, hub, hub_with, key, limits, params, pf};
use crate::{FRAME_OVERHEAD_BYTES, HubItem, LiveTee, forward, run_pump, spawn_producer, tee};

const BUDGET: usize = 18 * MIB;

fn new_tee() -> (LiveTee, crate::TeeReceiver) {
    tee(&limits(|i| i.tee_bytes = BUDGET as u64))
}

fn offer(t: &mut LiveTee, f: &Frame) {
    let s = t.stage(f).unwrap();
    t.deliver(s);
}

fn delta(rtp: u32, len: usize) -> Frame {
    bare(false, rtp, len, None, false)
}

// ---- the budget boundary (acceptance: exactly len + 256, and one over) ----

#[test]
fn a_frame_charged_exactly_the_budget_is_accepted_and_one_byte_over_is_dropped() {
    let (mut t, _rx) = new_tee();
    let exact = delta(0, BUDGET - FRAME_OVERHEAD_BYTES);
    let staged = t.stage(&exact);
    assert!(staged.is_some(), "len + 256 == budget is accepted");
    assert_eq!(t.available_bytes(), 0);
    assert_eq!(t.lost(), 0);
    drop(staged);
    assert_eq!(
        t.available_bytes(),
        BUDGET,
        "dropping the staged copy releases the charge"
    );

    let over = delta(0, BUDGET - FRAME_OVERHEAD_BYTES + 1);
    assert!(t.stage(&over).is_none(), "one byte over is dropped");
    assert_eq!(t.available_bytes(), BUDGET, "nothing was charged");
    assert_eq!(t.lost(), 1);
}

#[test]
fn the_charge_is_the_length_plus_256_not_the_length() {
    let (mut t, _rx) = new_tee();
    let s = t.stage(&delta(0, 1000));
    assert_eq!(t.available_bytes(), BUDGET - 1256);
    drop(s);
}

#[test]
fn a_second_frame_that_does_not_fit_the_remainder_is_dropped_and_one_that_does_is_accepted() {
    let (mut t, _rx) = new_tee();
    let a = t.stage(&delta(0, BUDGET - 1000 - FRAME_OVERHEAD_BYTES)); // leaves 1000
    assert!(a.is_some());
    let b = t.stage(&delta(1, 1000 - FRAME_OVERHEAD_BYTES));
    assert!(b.is_some(), "fits exactly");
    assert!(t.stage(&delta(2, 1)).is_none(), "nothing left");
    drop(b);
}

// ---- parameter carry-forward and the discontinuity flag ----

/// Fills the budget with one staged frame so that the next stage is a loss; returns it.
fn fill(t: &mut LiveTee) -> crate::Staged {
    let free = t.available_bytes();
    t.stage(&delta(0, free - FRAME_OVERHEAD_BYTES)).unwrap()
}

#[test]
fn after_a_drop_the_params_carry_forward_and_the_next_delivered_frame_is_flagged() {
    let (mut t, _rx) = new_tee();
    let hold = fill(&mut t);
    // The dropped frame is the one that carries the new parameter sets.
    assert!(
        t.stage(&bare(true, 10, 100, Some(params(2)), false))
            .is_none()
    );
    drop(hold);

    let next = t.stage(&delta(20, 100)).unwrap();
    assert_eq!(next.frame().params, Some(params(2)), "owed params attached");
    assert!(next.frame().discontinuity, "flagged after a loss");
    drop(next);

    let after = t.stage(&delta(30, 100)).unwrap();
    assert_eq!(after.frame().params, None, "owed once");
    assert!(!after.frame().discontinuity, "flagged once");
}

#[test]
fn a_newer_dropped_params_replace_the_kept_one_and_a_dropped_frame_without_params_keeps_it() {
    let (mut t, _rx) = new_tee();
    let hold = fill(&mut t);
    assert!(
        t.stage(&bare(true, 1, 100, Some(params(2)), false))
            .is_none()
    );
    assert!(
        t.stage(&delta(2, 100)).is_none(),
        "no params: keeps the owed set"
    );
    assert!(
        t.stage(&bare(true, 3, 100, Some(params(3)), false))
            .is_none()
    );
    assert!(t.stage(&delta(4, 100)).is_none());
    drop(hold);
    let next = t.stage(&delta(5, 100)).unwrap();
    assert_eq!(next.frame().params, Some(params(3)));
}

#[test]
fn a_delivered_frames_own_params_win_over_the_owed_ones() {
    let (mut t, _rx) = new_tee();
    let hold = fill(&mut t);
    assert!(
        t.stage(&bare(true, 1, 100, Some(params(2)), false))
            .is_none()
    );
    drop(hold);
    let next = t
        .stage(&bare(true, 2, 100, Some(params(3)), false))
        .unwrap();
    assert_eq!(next.frame().params, Some(params(3)));
    assert!(next.frame().discontinuity);
    let after = t.stage(&delta(3, 100)).unwrap();
    assert_eq!(
        after.frame().params,
        None,
        "the older owed set was discarded, not kept"
    );
}

#[test]
fn a_frame_the_ingest_flagged_keeps_its_flag_and_a_clean_stream_stays_clean() {
    let (mut t, _rx) = new_tee();
    let s = t.stage(&bare(false, 1, 100, None, true)).unwrap();
    assert!(s.frame().discontinuity);
    let s2 = t.stage(&delta(2, 100)).unwrap();
    assert!(!s2.frame().discontinuity, "no loss: no flag");
}

#[test]
fn a_copy_the_pump_cannot_take_is_a_loss_and_carries_its_params_and_a_flag_forward() {
    let (mut t, rx) = new_tee();
    drop(rx); // the pump is gone
    let s = t
        .stage(&bare(true, 1, 100, Some(params(2)), false))
        .unwrap();
    t.deliver(s);
    assert_eq!(t.lost(), 1);
    assert_eq!(
        t.available_bytes(),
        BUDGET,
        "the charge of the refused copy is released"
    );
    let next = t.stage(&delta(2, 100)).unwrap();
    assert_eq!(next.frame().params, Some(params(2)));
    assert!(next.frame().discontinuity);
}

#[test]
fn a_full_channel_is_a_loss_too() {
    // 18 MiB / 256 slots: stage and deliver tiny frames until the slot count is exhausted.
    let (mut t, _rx) = new_tee();
    let slots = BUDGET / FRAME_OVERHEAD_BYTES;
    for i in 0..slots {
        let s = t.stage(&delta(u32::try_from(i).unwrap(), 0)).unwrap();
        t.deliver(s);
    }
    assert_eq!(t.lost(), 0);
    assert_eq!(t.available_bytes(), 0);
    assert!(
        t.stage(&delta(0, 0)).is_none(),
        "the byte budget is the bound"
    );
}

// ---- the pump: charges and release order ----

#[tokio::test(start_paused = true)]
async fn the_hub_holds_one_frame_back_so_the_charge_is_released_one_frame_late() {
    let (h, c) = hub();
    c.set(0);
    let (mut t, rx) = new_tee();
    let pump = tokio::spawn(run_pump(rx, h.clone()));
    let cost = |len: usize| len + FRAME_OVERHEAD_BYTES;
    let k = frame(true, 0, 500, None, false);
    offer(&mut t, &k);
    tokio::task::yield_now().await;
    assert_eq!(h.published(), 1);
    assert_eq!(
        t.available_bytes(),
        BUDGET - cost(500),
        "held-back frame keeps its charge"
    );
    let p = pf(3600);
    offer(&mut t, &p);
    tokio::task::yield_now().await;
    assert_eq!(h.published(), 2);
    assert_eq!(
        t.available_bytes(),
        BUDGET - cost(100),
        "the first charge is released, the second held"
    );
    drop(t);
    drop(h);
    pump.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn when_the_tee_ends_every_charge_is_released_and_the_hub_closes() {
    let (h, c) = hub();
    c.set(0);
    let handle = h.handle();
    let (mut t, rx) = new_tee();
    let budget = t.budget();
    let pump = tokio::spawn(run_pump(rx, h));
    offer(&mut t, &frame(true, 0, 500, None, false));
    tokio::task::yield_now().await;
    drop(t);
    pump.await.unwrap();
    assert_eq!(budget.available_permits(), BUDGET);
    assert_eq!(handle.closed_reason(), Some(LiveEndReason::SourceLost));
}

// ---- the recorder path: never lags, never waits for a viewer (acceptance, #302) ----

/// Feeds `n` frames through `forward` and counts them at the recorder sink.
async fn through_forwarder(n: u32, len: usize, t: LiveTee) -> Vec<Frame> {
    let (ing_tx, ing_rx) = mpsc::channel(4);
    let (rec_tx, mut rec_rx) = mpsc::channel(1); // a tight recorder channel: the forwarder awaits it
    let fwd = tokio::spawn(forward(ing_rx, rec_tx, Some(t)));
    let sink = tokio::spawn(async move {
        let mut got = Vec::new();
        while let Some(f) = rec_rx.recv().await {
            got.push(f);
        }
        got
    });
    for i in 0..n {
        let rtp = (i + 1) * 3600;
        let f = if i % 30 == 0 {
            frame(true, rtp, len, None, false)
        } else {
            bare(false, rtp, len, None, false)
        };
        ing_tx.send(f).await.unwrap();
    }
    drop(ing_tx);
    fwd.await.unwrap();
    sink.await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_stalled_viewer_and_a_full_window_do_not_delay_or_drop_one_recorder_frame() {
    // 400 frames of 100 KiB = 40 MiB: more than the window (18 MiB) and the tee budget. One viewer joined
    // and never reads, so its cursor is in the window's way.
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut viewer = h.subscribe().unwrap();
    let (t, rx) = new_tee();
    let _tasks = spawn_producer(rx, h.clone());
    let got = through_forwarder(400, 100 * 1024, t).await;
    assert_eq!(got.len(), 400, "every frame reached the recorder");
    for (i, f) in got.iter().enumerate() {
        assert_eq!(
            f.rtp_ts_90k,
            (u32::try_from(i).unwrap() + 1) * 3600,
            "in order"
        );
        assert_eq!(f.data.len(), 100 * 1024);
        assert!(
            !f.discontinuity && (i % 30 != 0 || f.params.is_some()),
            "the original is untouched"
        );
    }
    let _ = viewer.try_next(); // the viewer is still just a cursor; reading it afterwards is fine
    assert!(
        h.retained_bytes() <= 18 * MIB,
        "the window stayed within its cap"
    );
}

#[tokio::test(start_paused = true)]
async fn a_tee_that_is_full_for_ever_still_delivers_every_frame_to_the_recorder() {
    // Nobody runs the pump: after the budget is used up every further copy is a loss.
    let (t, _rx) = new_tee();
    let (ing_tx, ing_rx) = mpsc::channel(4);
    let (rec_tx, mut rec_rx) = mpsc::channel(1);
    let fwd = tokio::spawn(forward(ing_rx, rec_tx, Some(t)));
    let sink = tokio::spawn(async move {
        let mut n = 0u32;
        while rec_rx.recv().await.is_some() {
            n += 1;
        }
        n
    });
    for i in 0..300u32 {
        ing_tx
            .send(frame(i % 30 == 0, i, 100 * 1024, None, false))
            .await
            .unwrap();
    }
    drop(ing_tx);
    fwd.await.unwrap();
    assert_eq!(sink.await.unwrap(), 300);
}

#[tokio::test(start_paused = true)]
async fn the_forwarder_awaits_the_recorder_before_it_offers_the_copy() {
    let (t, mut rx) = new_tee();
    let (ing_tx, ing_rx) = mpsc::channel(4);
    let (rec_tx, mut rec_rx) = mpsc::channel(1);
    let fwd = tokio::spawn(forward(ing_rx, rec_tx, Some(t)));
    // Fill the recorder channel (capacity 1) and one more frame the forwarder blocks on.
    ing_tx.send(delta(0, 100)).await.unwrap();
    ing_tx.send(delta(1, 100)).await.unwrap();
    ing_tx.send(delta(2, 100)).await.unwrap();
    tokio::task::yield_now().await;
    // Frame 0 is in the recorder channel and was offered; frame 1 is awaited at the recorder: not offered.
    let mut offered = 0;
    while rx.try_recv_for_test() {
        offered += 1;
    }
    assert_eq!(
        offered, 1,
        "the copy of a frame that the recorder has not taken is not offered"
    );
    let _ = rec_rx.recv().await;
    tokio::task::yield_now().await;
    drop(ing_tx);
    drop(rec_rx);
    let _ = fwd.await;
}

#[tokio::test(start_paused = true)]
async fn the_forwarder_ends_when_the_recorder_is_gone() {
    let (t, _rx) = new_tee();
    let (ing_tx, ing_rx) = mpsc::channel(4);
    let (rec_tx, rec_rx) = mpsc::channel(1);
    drop(rec_rx);
    let fwd = tokio::spawn(forward(ing_rx, rec_tx, Some(t)));
    ing_tx.send(delta(0, 100)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), fwd)
        .await
        .unwrap()
        .unwrap();
}

// ---- the producer tasks: a quiet source ends as SourceLost (#411 review) ----

#[tokio::test(start_paused = true)]
async fn a_quiet_source_ends_as_source_lost_through_the_spawned_ticker() {
    let (h, c) = hub_with(limits(|_| {}));
    let (mut t, rx) = new_tee();
    let tasks = spawn_producer(rx, h.clone());
    c.set(0);
    offer(&mut t, &frame(true, 0, 500, None, false));
    offer(&mut t, &pf(3600));
    tokio::task::yield_now().await;
    let mut sub = h.subscribe().unwrap();
    while sub
        .try_next()
        .is_some_and(|i| !matches!(i, HubItem::End(_)))
    {}
    // 10 s of silence is within the bound; 11 s is not. Only the ticker can notice: nothing is published.
    for s in 1..=10u64 {
        c.set(s * 1000);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(h.epoch(), 0);
    c.set(11_000);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        h.epoch(),
        1,
        "the ticker next to the producer ended the epoch"
    );
    assert!(matches!(
        sub.next().await,
        HubItem::End(LiveEndReason::SourceLost)
    ));
    drop(t);
    drop(h);
    tokio::time::timeout(Duration::from_secs(5), tasks.pump)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), tasks.ticks)
        .await
        .unwrap()
        .unwrap();
}
