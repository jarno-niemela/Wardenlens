//! Round-2 adversary tests for the live fMP4 pump (#301): the per-chunk write deadline, the final
//! `wlnd` wait and shutdown while a write is blocked. Paused clock, synthetic data only.
//! Slots are observed through the caps (a leaked slot turns the next request into `429`), the hub
//! subscriptions through the fake's own count.

use std::time::Duration;

use super::support::*;
use axum::http::StatusCode;
use wardenlens_api::shutdown_channel;
use wardenlens_core::live::{LiveEndReason, LiveItem, LiveLimits, LiveLimitsInput};

const WT: Duration = Duration::from_secs(5);

// ---- the per-chunk deadline --------------------------------------------------------------------

/// Fragment 1 is taken 1 ms before its deadline; fragment 2 arrives exactly at that (old)
/// deadline. Fragment 2 gets a full write timeout of its own: no cut at the old deadline, a cut
/// at its own.
#[tokio::test(start_paused = true)]
async fn a_chunk_queued_exactly_at_the_previous_deadline_gets_a_full_timeout() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    tokio::time::sleep(MS).await;
    rig.hub.fragment(0, 2);
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "cut at the previous chunk's deadline"
    );
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "cut before fragment 2's own deadline"
    );
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "fragment 2 untaken past its deadline"
    );
    until("cursor released", || rig.hub.open() == 0).await;
    drop((body, end));
}

/// A reader that takes every chunk 1 ms before its deadline while the camera floods is slow but
/// never stalled: it must get every fragment, in order, and never be cut.
#[tokio::test(start_paused = true)]
async fn a_reader_always_just_in_time_is_never_cut_and_misses_nothing() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (mut body, mut end) = opened(&rig).await;
    for seq in 1..=20 {
        rig.hub.fragment(0, seq);
    }
    settle().await;
    for seq in 1..=20 {
        tokio::time::sleep(WT.saturating_sub(MS)).await;
        settle().await;
        assert!(!aborted_now(&mut end), "cut before fragment {seq} was due");
        assert_eq!(chunk(&mut body).await.unwrap(), fragment(seq).bytes);
        settle().await;
    }
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(2));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end));
    until("released", || rig.hub.open() == 0).await;
}

/// Fragment 2 waits behind an untaken fragment 1; fragment 1 is taken at 4 s. Fragment 2 is then
/// queued at 4 s and must be cut at 9 s, neither at fragment 1's deadline (5 s) nor later.
#[tokio::test(start_paused = true)]
async fn a_chunk_that_waited_for_room_is_timed_from_when_it_was_queued() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    rig.hub.fragment(0, 2);
    settle().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "cut before fragment 2's own deadline"
    );
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "fragment 2 was not cut at its deadline"
    );
    drop((body, end));
}

/// The deadline is cleared when the chunk was taken; a silent camera afterwards ends the stream at
/// the idle bound with `wlnd` 3, delivered to the reader, never by an abort.
#[tokio::test(start_paused = true)]
async fn a_silent_camera_after_a_taken_chunk_ends_at_the_idle_bound_with_wlnd() {
    let rig = rig_with(one_per_principal());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    let got = tokio::time::timeout(Duration::from_secs(61), chunk(&mut body))
        .await
        .expect("no end at the idle bound");
    assert_eq!(got.unwrap(), wlnd(3));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end), "a reader that kept up was aborted");
    settle().await;
    assert_eq!(rig.hub.open(), 0);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The minimum write timeout (1 s) at its edges.
#[tokio::test(start_paused = true)]
async fn the_minimum_write_timeout_cuts_at_one_second_and_not_before() {
    let rig = rig_with(limits(|l| l.write_timeout_secs = 1));
    let (body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1).saturating_sub(MS)).await;
    settle().await;
    assert!(!aborted_now(&mut end));
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(aborted_now(&mut end));
    drop((body, end));
}

// ---- the final wlnd ----------------------------------------------------------------------------

/// The wlnd taken 1 ms before its deadline: a clean end, no abort, everything freed at once.
#[tokio::test(start_paused = true)]
async fn a_wlnd_taken_just_in_time_ends_cleanly_without_an_abort() {
    let rig = rig_with(one_per_principal());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(1));
    assert!(chunk(&mut body).await.is_none());
    settle().await;
    assert!(!aborted_now(&mut end));
    assert_eq!(rig.hub.open(), 0);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The wlnd waited behind an untaken fragment taken at 4 s: the wlnd is queued at 4 s and the
/// reader that takes it at 8.999 s gets a clean end (its deadline is its own, not the fragment's).
#[tokio::test(start_paused = true)]
async fn a_wlnd_that_waited_for_room_has_its_own_deadline() {
    let rig = rig_with(one_per_principal());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(!aborted_now(&mut end), "cut before the wlnd's own deadline");
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(2));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end));
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The peer goes away while the pump waits for it to take the final wlnd: the slot is free at once,
/// without waiting for the write timeout and without an abort.
#[tokio::test(start_paused = true)]
async fn a_peer_gone_during_the_final_wlnd_wait_frees_the_slot_at_once() {
    let rig = rig_with(one_per_principal());
    let (body, mut end) = opened(&rig).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    drop(body);
    settle().await;
    let t = tokio::time::Instant::now();
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    assert_eq!(
        tokio::time::Instant::now(),
        t,
        "the slot waited on the clock"
    );
    assert!(!aborted_now(&mut end), "a peer that left was aborted");
}

// ---- shutdown while a write is blocked ---------------------------------------------------------

/// The stop fires while the pump is blocked sending fragment 2 behind an untaken fragment 1 and the
/// reader never reads again: the connection is still cut at fragment 1's deadline and the cursor
/// released; the slot comes back once the connection ends.
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_blocked_write_to_a_stalled_reader_still_cuts_at_the_deadline() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.fragment(0, 2);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    trigger.fire();
    settle().await;
    tokio::time::sleep(Duration::from_secs(4) + MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "a stalled reader outlived the deadline after a stop"
    );
    assert_eq!(rig.hub.open(), 0);
    drop(end);
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    drop(body);
}

/// The stop fires while fragment 2 waits behind fragment 1; the reader then resumes. It gets at
/// most what the pump had already committed (fragments 1 and 2), then wlnd 5, then nothing.
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_blocked_write_then_a_resumed_reader_gets_wlnd_5() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (mut body, mut end) = opened(&rig).await;
    for seq in 1..=5 {
        rig.hub.fragment(0, seq);
    }
    settle().await;
    trigger.fire();
    settle().await;
    let mut got = Vec::new();
    loop {
        let c = chunk(&mut body).await.unwrap();
        if c == wlnd(5) {
            break;
        }
        got.push(c);
    }
    assert!(chunk(&mut body).await.is_none(), "bytes after wlnd");
    assert!(got.len() <= 2, "{} fragments after the stop", got.len());
    assert!(!aborted_now(&mut end));
    settle().await;
    assert_eq!(rig.hub.open(), 0);
}

/// A stop while the pump waits for the final wlnd to be taken by a stalled reader: still cut at
/// the wlnd's deadline, never held longer.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_final_wlnd_wait_is_still_bounded_by_the_write_timeout() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    trigger.fire();
    tokio::time::sleep(WT + MS).await;
    settle().await;
    assert!(aborted_now(&mut end));
    drop(end);
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    drop(body);
}
