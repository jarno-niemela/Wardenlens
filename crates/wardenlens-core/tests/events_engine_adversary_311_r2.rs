//! Round-2 adversarial tests for #311: the rewritten `expire` (pop unconditionally, clear
//! `scheduled`, re-sync). A deadline that a handled deadline re-creates at the *same* instant must
//! still be registered and fire in the same pass; and `expire` must terminate at the top of the
//! monotonic range.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::cast_possible_wrap,
    clippy::as_conversions,
    clippy::assert_is_empty,
    reason = "adversarial test code"
)]

use std::sync::mpsc;
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, EventId, EventKind, EventSource,
    RawSignal, SignalState, Transition,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;

fn arr(mono: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(T0 + (mono % 1_000_000_000) as i64).unwrap(),
        mono: MonoMs::from_millis(mono),
    }
}

fn cam() -> CameraId {
    CameraId::new("c").unwrap()
}

fn sig(state: SignalState, mono: u64) -> EngineInput {
    EngineInput::Signal(RawSignal::new(
        cam(),
        EventKind::Motion,
        EventSource::ALL[0],
        state,
        arr(mono),
    ))
}

fn lost(mono: u64) -> EngineInput {
    EngineInput::Lost {
        camera: cam(),
        source: EventSource::ALL[0],
        at: arr(mono),
    }
}

fn engine(hold: u64) -> Engine {
    Engine::new(
        EnginePolicy::new(
            DurationMs::from_millis(hold),
            DurationMs::from_millis(600_000),
        )
        .unwrap(),
        EventId::new(1).unwrap(),
    )
}

fn feed(e: &mut Engine, inputs: Vec<EngineInput>) -> Vec<Transition> {
    let mut out = Vec::new();
    for i in inputs {
        e.step(i, &mut out);
    }
    out
}

/// Drains the burst-10 bucket at mono `base..base+10` with Active+Lost (each closes at once).
fn drain(e: &mut Engine, base: u64) {
    let mut ins = Vec::new();
    for i in 0..10 {
        ins.push(sig(SignalState::Active, base + i));
        ins.push(lost(base + i));
    }
    let out = feed(e, ins);
    assert_eq!(
        out.iter().filter(|t| t.change == Change::Opened).count(),
        10
    );
    assert_eq!(
        out.iter().filter(|t| t.change == Change::Closed).count(),
        10
    );
    assert!(e.open_events().next().is_none());
}

/// A pending open whose stop's hold ends exactly at its token instant: the token deadline opens it,
/// the re-derived hold deadline equals the popped one, and it must still be registered and fire in
/// the same pass (stopped at the stop's wall time). Kills the mutant that drops
/// `k.scheduled = None` in `expire` (the event would stay open with no deadline at all).
#[test]
fn a_hold_that_ends_at_the_token_instant_still_closes_in_the_same_pass() {
    for (hold, stop) in [(1u64, 9_999u64), (5_000, 5_000), (9_000, 1_000)] {
        assert_eq!(stop + hold, 10_000);
        let mut e = engine(hold);
        drain(&mut e, 0); // first take at mono 0 anchors the bucket: next token at 10,000
        let out = feed(
            &mut e,
            vec![
                sig(SignalState::Active, 20),
                sig(SignalState::Inactive, stop),
            ],
        );
        assert!(out.is_empty(), "hold {hold}: still pending: {out:?}");
        assert_eq!(
            e.scheduled(),
            1,
            "hold {hold}: the token deadline is registered"
        );
        assert!(feed(&mut e, vec![EngineInput::Tick(arr(9_999))]).is_empty());
        let out = feed(&mut e, vec![EngineInput::Tick(arr(10_000))]);
        let got: Vec<(Change, i64, Option<i64>, Option<EndReason>)> = out
            .iter()
            .map(|t| {
                (
                    t.change,
                    t.event.started_at().as_i64() - T0,
                    t.event.ended_at().map(|u| u.as_i64() - T0),
                    t.event.end_reason(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (Change::Opened, 20, None, None),
                (
                    Change::Closed,
                    20,
                    Some(stop as i64),
                    Some(EndReason::Stopped)
                ),
            ],
            "hold {hold}"
        );
        assert!(
            e.open_events().next().is_none(),
            "hold {hold}: nothing left open"
        );
        assert_eq!(e.scheduled(), 0, "hold {hold}: no deadline left");
    }
}

/// Same coincidence, reached by a later input instead of a Tick: an Inactive at mono 10,000 with
/// hold 0 makes the opened event's hold deadline equal the token instant just handled.
#[test]
fn a_zero_hold_stop_at_the_token_instant_closes_at_once() {
    let mut e = engine(0);
    drain(&mut e, 0);
    assert!(feed(&mut e, vec![sig(SignalState::Active, 20)]).is_empty());
    let out = feed(&mut e, vec![sig(SignalState::Inactive, 10_000)]);
    let changes: Vec<Change> = out.iter().map(|t| t.change).collect();
    assert_eq!(changes, vec![Change::Opened, Change::Closed]);
    assert_eq!(out[1].event.ended_at().unwrap().as_i64() - T0, 10_000);
    assert_eq!(e.scheduled(), 0);
}

/// `expire` terminates (and never panics) when every deadline saturates at `u64::MAX`: a pending
/// queue behind an empty bucket at the very top of the monotonic range, then Ticks at `u64::MAX`.
/// Generous hang guard only; no timing decides the result.
#[test]
fn expire_terminates_at_the_top_of_the_monotonic_range() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let base = u64::MAX - 20;
        let mut e = engine(5_000);
        drain(&mut e, base);
        let mut ins = Vec::new();
        for i in 0..8u64 {
            ins.push(sig(SignalState::Active, base + 10 + i));
            ins.push(lost(base + 10 + i));
        }
        ins.push(EngineInput::Tick(arr(u64::MAX)));
        ins.push(EngineInput::Tick(arr(u64::MAX)));
        ins.push(EngineInput::Shutdown(arr(u64::MAX)));
        let out = feed(&mut e, ins);
        tx.send((out.len(), e.scheduled(), e.open_events().count()))
            .unwrap();
    });
    let (_n, scheduled, open) = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("expire did not terminate (or panicked)");
    assert_eq!(scheduled, 0);
    assert_eq!(open, 0);
}
