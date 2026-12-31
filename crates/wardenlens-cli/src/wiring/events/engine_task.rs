//! The engine task (ADR 0007 section 6): one task owns the [`Engine`], reads the intake queue and
//! a 250 ms tick in a `biased` select that polls the intake first, and publishes each step to the
//! [`Hub`]. **It never awaits the store**: a step is a handful of ordered-map operations and one
//! `Hub::publish`, so R7 does not depend on the database.
//!
//! What the judges send comes in a queue of its own, which is read after the intake, and what they have
//! to know is offered without waiting ([`Judges`]).
//!
//! The task ends when every sender of the intake is gone (the orchestrator drops them after the
//! sources have stopped, so the queue is drained first) and then feeds `Shutdown`, which closes
//! every open event as `restart` (a truncated event) and publishes those closes like any other
//! step.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Engine, EngineCounters, EngineInput, Event, EventId, EventSource, SourceItem,
    Transition,
};
use wardenlens_core::time::{Clock, MonoMs, MonotonicClock};

use super::hub::Hub;
use super::judges::{FromJudge, Judges};
use super::wall_ms;

/// The engine's tick (ADR 0007 section 6).
pub(crate) const TICK: Duration = Duration::from_millis(250);
/// The intake queue's capacity: a full queue pauses the sources, never the video path.
pub(crate) const INTAKE_CAPACITY: usize = 1_024;

/// What the source tasks hand the engine task.
#[derive(Debug)]
pub(crate) enum Item {
    /// What a [`wardenlens_core::events::SignalSource`] yielded.
    Source(SourceItem),
    /// The source ended for good (a permanent failure): its open events must not stay open.
    Ended {
        camera: CameraId,
        source: EventSource,
    },
}

/// Runs until the intake is closed and empty, then closes the open events. Returns the engine so a
/// caller can read its counters.
pub(crate) async fn run<W: Clock, M: MonotonicClock>(
    engine: Engine,
    hub: Arc<Hub>,
    (mut intake, mut judged): (mpsc::Receiver<Item>, mpsc::Receiver<FromJudge>),
    (wall, mono): (W, M),
    tick: Duration,
) -> Engine {
    let mut ticker = tokio::time::interval(tick);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let now = || Arrival {
        wall: wall_ms(&wall),
        mono: mono.now(),
    };
    let mut steps = Steps {
        engine,
        hub,
        judges: Judges::default(),
        seen: Seen::default(),
    };
    loop {
        let input = tokio::select! {
            biased;
            item = intake.recv() => match item {
                None => break,
                Some(Item::Source(SourceItem::Signal(s))) => Some(EngineInput::Signal(s)),
                Some(Item::Source(SourceItem::Lost { camera, source, at })) => {
                    Some(EngineInput::Lost { camera, source, at })
                }
                // A (re)connection changes nothing in the engine: the camera's initial state
                // arrives as ordinary signals.
                Some(Item::Source(_)) => None,
                Some(Item::Ended { camera, source }) => {
                    Some(EngineInput::Lost { camera, source, at: now() })
                }
            },
            Some(message) = judged.recv() => match message {
                FromJudge::Join { camera, notices } => {
                    steps.judges.join(camera, notices);
                    None
                }
                // The frame may be older than what the engine has seen since; the lease counts from it.
                FromJudge::Analysed { camera, frame } => {
                    Some(EngineInput::Analysis { camera, at: now().at(frame) })
                }
                FromJudge::VideoArrives { camera } => {
                    Some(EngineInput::VideoArrives { camera, at: now() })
                }
                // Not the time of the evidence: a verdict that waited here must meet its deadline.
                FromJudge::Judged { camera, judgement } => {
                    Some(judgement.input(camera, now()))
                }
                FromJudge::MadeReal { event, is_change } => {
                    steps.made_real(event, is_change, now());
                    None
                }
            },
            _ = ticker.tick() => {
                for camera in steps.judges.ended() {
                    let at = now();
                    steps.step(EngineInput::JudgeEnded { camera, at }, at.mono);
                }
                Some(EngineInput::Tick(now()))
            },
        };
        match input {
            Some(input @ (EngineInput::Judged { id, .. } | EngineInput::FilterOff { id, .. })) => {
                steps.judged(id, input, now().mono);
            }
            Some(input) => steps.step(input, now().mono),
            None => {}
        }
    }
    steps.step(EngineInput::Shutdown(now()), now().mono);
    steps.engine
}

/// The counters already logged, so each increase is logged once.
#[derive(Default)]
pub(super) struct Seen {
    latches: u64,
    invalid: u64,
    evicted: u64,
}

/// The engine and what follows each of its steps.
struct Steps {
    engine: Engine,
    hub: Arc<Hub>,
    judges: Judges,
    seen: Seen,
}

impl Steps {
    /// One step, taken at `now`: never before an instant the engine knows, because all use one clock.
    fn step(&mut self, input: EngineInput, now: MonoMs) {
        let mut out = Vec::new();
        self.engine.step(input, &mut out);
        self.after(out, now);
    }

    /// What follows a step that was taken at `now`.
    fn after(&mut self, out: Vec<Transition>, now: MonoMs) {
        // Before the next step: the engine knows a closed event for a while only.
        self.judges.tell(&self.engine, &out, now);
        self.hub.publish(out);
        report(self.engine.counters(), &mut self.seen);
    }

    /// A user has said that `event` is real, and the store has it so; `is_change` if it had not before.
    fn made_real(&mut self, event: Event, is_change: bool, at: Arrival) {
        let mut out = Vec::new();
        let only_stored = if is_change {
            self.engine.made_real(event, at, &mut out)
        } else {
            self.engine.real_if_held(&event, at, &mut out);
            None
        };
        self.after(out, at.mono);
        if let Some(t) = only_stored {
            self.hub.announce(t);
        }
    }

    /// The step of a verdict on event `id`. The judge has logged it before the engine decides, so a verdict that comes
    /// too late is logged here once more.
    fn judged(&mut self, id: EventId, input: EngineInput, now: MonoMs) {
        let ignored = |c: EngineCounters| {
            let unknown = c
                .verdicts_unknown_event
                .saturating_add(c.verdicts_wrong_kind);
            c.verdicts_refused.saturating_add(unknown)
        };
        let before = ignored(self.engine.counters());
        self.step(input, now);
        if ignored(self.engine.counters()) > before {
            tracing::debug!(
                event = id.get(),
                "the engine refused a verdict; the event stays as it is"
            );
        }
    }
}

/// Logs each counter that says something is wrong, once per increase.
pub(super) fn report(counters: EngineCounters, seen: &mut Seen) {
    if counters.latches_set > seen.latches {
        seen.latches = counters.latches_set;
        tracing::warn!(
            latched = counters.latches_set,
            "an event source stayed active for the maximum duration and is latched until it reports inactive"
        );
    }
    if counters.invalid_transitions > seen.invalid {
        seen.invalid = counters.invalid_transitions;
        tracing::error!(
            invalid = counters.invalid_transitions,
            "the event engine built an invalid transition"
        );
    }
    if counters.kept_evicted > seen.evicted {
        seen.evicted = counters.kept_evicted;
        tracing::error!(
            evicted = counters.kept_evicted,
            "the event engine gave up closed events before their time for a late verdict was over"
        );
    }
}
