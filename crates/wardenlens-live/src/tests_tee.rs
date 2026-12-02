//! Ticket #412: the byte-budgeted tee, the parameter carry-forward, the recorder path and the producer tasks.
//! Fake clocks and paused time only (TEST-5); synthetic frames only.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::many_single_char_names,
    reason = "test fixtures: byte arithmetic on test numbers and short names"
)]

use std::time::Duration;

use wardenlens_core::live::LiveEndReason;
use wardenlens_core::video::Frame;

use crate::tee::run_pump;
use crate::tests::{MIB, at, bare, frame, hub, hub_with, key, limits, params, pf};
use crate::{FRAME_OVERHEAD_BYTES, HubItem, LiveTee, spawn_producer, tee};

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
fn fill(t: &mut LiveTee) -> crate::tee::Staged {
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
fn the_byte_budget_not_the_slot_count_bounds_the_queue() {
    // Zero-length frames cost 256 B each: the budget is used up exactly when the slot count is. The channel's
    // `Full` arm in `deliver` is defensive: the byte budget always bites first.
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
    tokio::time::timeout(Duration::from_secs(5), pump)
        .await
        .unwrap()
        .unwrap();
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
    tokio::time::timeout(Duration::from_secs(5), pump)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(budget.available_permits(), BUDGET);
    assert_eq!(handle.closed_reason(), Some(LiveEndReason::SourceLost));
}

// ---- offer never waits: a stalled viewer and a full window cannot block the recorder's thread ----
// (the recorder side, every frame reaching the recorder, is tested in the cli: `wiring::live`)

/// A synchronous loop with a stalled viewer, a full window and a tee that outgrows its budget: `offer` returns
/// every time (this test would hang or panic otherwise) and only counts losses.
#[tokio::test(start_paused = true)]
async fn offer_never_waits_with_a_stalled_viewer_and_a_full_window() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let _viewer = h.subscribe().unwrap(); // joined, never reads
    let (mut t, rx) = new_tee();
    let tasks = spawn_producer(rx, h.clone());
    for i in 0..400u32 {
        // 40 MiB in all: more than the window (18 MiB) and the tee budget.
        t.offer(&frame(i % 30 == 0, (i + 1) * 3600, 100 * 1024, None, false));
        if i % 7 == 0 {
            tokio::task::yield_now().await;
        }
    }
    assert!(
        h.retained_bytes() <= BUDGET,
        "the window stayed within its cap"
    );
    drop(t);
    drop(h);
    tokio::time::timeout(Duration::from_secs(5), tasks.pump)
        .await
        .unwrap()
        .unwrap();
}

/// Nobody runs the pump: after the budget is used up every further offer is a loss, none blocks.
#[test]
fn offer_with_no_pump_loses_frames_after_the_budget_and_never_waits() {
    let (mut t, _rx) = new_tee();
    for i in 0..300u32 {
        t.offer(&frame(i % 30 == 0, i, 100 * 1024, None, false));
    }
    assert!(t.lost() > 0 && t.lost() < 300, "lost {}", t.lost());
    assert!(t.available_bytes() < BUDGET);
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
