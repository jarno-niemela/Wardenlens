//! The event engine (ADR 0007 section 4): a pure state machine. Raw signals from one or more
//! sources become opened, updated and closed events per `(camera, kind)` with the hold time, the
//! maximum duration, source-loss truncation, source merging and a per-key open rate limit.
//!
//! No clock, no I/O, no runtime (ARCH-1): the caller passes every input with its [`Arrival`] and
//! gets the [`Transition`]s of that step appended to a `Vec`.
//!
//! The verdict on a `motion` event (ADR 0017 section 6) comes in through two inputs of its own,
//! `Analysis` and `Judged`. Without them every event has the verdict `None` and nothing else changes.
//!
//! Deadlines run on the monotonic clock (`Arrival::mono`); stored times are wall-clock. Every input
//! first expires the deadlines at or before the engine's own clock `m = max(input.mono, last m)`,
//! then is applied, then expires again, so a rule's result does not depend on when a `Tick` ran. One
//! exception: the event that follows a filtered one at `max_open` starts on the wall clock of the input
//! that triggers the close, so across a step of that clock its start does depend on it. The
//! two verdict inputs skip the second time: `Judged` can open an event too (a late `Filtered`
//! releases the sources that a `max_open` close latched), but every timer they set, that event's
//! included, lies after `m`.
//!
//! One deviation from the ADR text, in the deadline index: the ADR keys it
//! `(deadline, camera, kind, type)` with one entry per deadline type. Here a key has **one** entry,
//! at its earliest deadline, and the key's own state names the type when it is popped. A key's
//! coinciding deadlines are still all reached (S3d): after the first is handled the next is
//! recomputed. Nothing can overwrite another deadline because a key has exactly one entry.

use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
use super::engine_key::OpenEv;
use super::engine_key::{BURST, KeyState};
#[cfg(test)]
use super::engine_rules::clamp_end;
use super::engine_rules::{Shared, Who, is_clamp, wall_before};
use super::engine_verdict::Word;
use super::{
    Arrival, EndReason, EventId, EventKind, EventSource, EventSources, RawSignal, SignalState,
    Transition, Verdict,
};
use crate::camera::CameraId;
use crate::time::{DurationMs, MonoMs, UnixMs};

/// Most `(camera, kind)` keys the engine keeps: 1,024 cameras (the registry's `MAX_CAMERAS`) times
/// the 8 event kinds (ADR 0007 section 4). A signal for a key beyond this is dropped and counted
/// (`EngineCounters::dropped_keys`): the service already refuses unknown cameras, so this is the
/// engine's own bound on hostile input (SEC-2).
pub const MAX_ENGINE_KEYS: usize = 8_192;

/// Longest `hold` the policy accepts (ADR 0007 section 4).
pub const MAX_HOLD_MS: u64 = 60_000;
/// Shortest `max_open` the policy accepts: more than the longest wait of a pending open (ADR 0007
/// section 4).
pub const MIN_MAX_OPEN_MS: u64 = 60_000;
/// Longest `max_open` the policy accepts: the stored duration cap (ADR 0007 section 4).
pub const MAX_MAX_OPEN_MS: u64 = 3_600_000;

/// Why [`EnginePolicy::new`] refused its input. Names the failed bound, never echoes the value.
///
/// ADR 0007 section 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EnginePolicyError {
    /// `hold` is above 60 s.
    #[error("hold is longer than 60000 ms")]
    HoldTooLong,
    /// `max_open` is below 60 s.
    #[error("max_open is shorter than 60000 ms")]
    MaxOpenTooShort,
    /// `max_open` is above 3,600 s.
    #[error("max_open is longer than 3600000 ms")]
    MaxOpenTooLong,
}

/// The engine's two tunables (ADR 0007 section 4; config keys `events.hold_secs` and
/// `events.max_open_secs`, section 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnginePolicy {
    hold: DurationMs,
    max_open: DurationMs,
    burst: u64,
}

impl EnginePolicy {
    /// A policy with the ADR bounds: `hold` 0 to 60 s, `max_open` 60 s to 3,600 s.
    ///
    /// # Errors
    /// [`EnginePolicyError`] naming the bound that failed.
    pub fn new(hold: DurationMs, max_open: DurationMs) -> Result<Self, EnginePolicyError> {
        if hold.as_millis() > MAX_HOLD_MS {
            return Err(EnginePolicyError::HoldTooLong);
        }
        if max_open.as_millis() < MIN_MAX_OPEN_MS {
            return Err(EnginePolicyError::MaxOpenTooShort);
        }
        if max_open.as_millis() > MAX_MAX_OPEN_MS {
            return Err(EnginePolicyError::MaxOpenTooLong);
        }
        Ok(Self {
            hold,
            max_open,
            burst: BURST,
        })
    }

    /// Any values and any burst, outside the config bounds, for the scenarios that need a small
    /// `max_open` or bucket (ADR 0007 table, R1 and G1). The engine itself accepts any value.
    #[cfg(test)]
    pub(super) fn unchecked(hold_ms: u64, max_open_ms: u64, burst: u64) -> Self {
        Self {
            hold: DurationMs::from_millis(hold_ms),
            max_open: DurationMs::from_millis(max_open_ms),
            burst,
        }
    }

    /// The hold time.
    #[must_use]
    pub fn hold(&self) -> DurationMs {
        self.hold
    }

    /// The maximum open duration.
    #[must_use]
    pub fn max_open(&self) -> DurationMs {
        self.max_open
    }
}

impl Default for EnginePolicy {
    /// 5 s hold, 600 s maximum (ADR 0007 section 4).
    fn default() -> Self {
        Self {
            hold: DurationMs::from_secs(5),
            max_open: DurationMs::from_secs(600),
            burst: BURST,
        }
    }
}

/// One input of an engine step (ADR 0007 section 4).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineInput {
    /// A raw activity signal.
    Signal(RawSignal),
    /// A source's connection dropped.
    Lost {
        /// The camera.
        camera: CameraId,
        /// The channel.
        source: EventSource,
        /// When it failed.
        at: Arrival,
    },
    /// The periodic tick: only guarantees that a deadline with no later input fires.
    Tick(Arrival),
    /// The video analysis of `camera` works: a lease of 5 s from `at`, the arrival of the newest
    /// valid frame, to be renewed every second. While it runs a `motion` event opens as `Pending`;
    /// when it ends, every `Pending` or `Filtered` event the engine holds for the camera becomes
    /// `None` (ADR 0017 section 6), except for complete evidence (see `Judged`), which each of these
    /// inputs ends.
    Analysis {
        /// The camera.
        camera: CameraId,
        /// When the newest valid frame arrived.
        at: Arrival,
    },
    /// A verdict on a `motion` event that is open or closed less than 30 s ago (ADR 0017 section 6).
    /// A change that [`Verdict::may_become`] allows emits one `Updated`; any other is only counted.
    /// `Pending` for a pending event says that a second look is running: it then becomes `None`
    /// 30 s after the open instead of 10 s.
    ///
    /// `Filtered` for a closed event is refused unless the newest valid frame was at most 2 s old at
    /// the close. If that event latched its sources, they are released and count as active again.
    ///
    /// With `complete` evidence, a `Filtered` event whose only source is the analysis stays so when the
    /// lease ends, and also closes so without a frame of the last 2 s (ADR 0019 section 4). For any
    /// other event it changes nothing. It holds until the next `Analysis` or `Judged` without it,
    /// until another source joins the event, or until `VideoArrives` or `JudgeEnded` ends it.
    Judged {
        /// The event.
        id: EventId,
        /// Its camera.
        camera: CameraId,
        /// The verdict.
        verdict: Verdict,
        /// The video is lost, and the judge has seen everything up to there, without any doubt.
        complete: bool,
        /// When the evidence arrived.
        at: Arrival,
    },
    /// Video of `camera` arrives again after a silence, whether anybody can judge it or not. If no
    /// `Analysis` follows within 10 s, no evidence is complete any more: somebody may be in that
    /// video. Then an event that only complete evidence hid becomes `None` (ADR 0019 section 4). Only
    /// the first of these inputs since the last `Analysis` counts.
    VideoArrives {
        /// The camera.
        camera: CameraId,
        /// When it arrived.
        at: Arrival,
    },
    /// Nobody judges the events of `camera` any more, so no evidence is complete.
    JudgeEnded {
        /// The camera.
        camera: CameraId,
        /// When that was noticed.
        at: Arrival,
    },
    /// The event would be `Filtered`, but the user does not want filtering: the verdict is `None`, and
    /// that is the only doubt. As a filtered one it does not silence its sources at `max_open`, with the
    /// same conditions (ADR 0017 section 12). A later `Judged` or a lost analysis takes that back.
    FilterOff {
        /// The event.
        id: EventId,
        /// Its camera.
        camera: CameraId,
        /// When the evidence arrived.
        at: Arrival,
    },
    /// The service stops: every open event closes as `restart`. No verdict is awaited any more, so
    /// what was `Pending` or `Filtered`, open or closed less than 30 s ago, becomes `None`.
    Shutdown(Arrival),
}

/// One open event as the engine holds it, for the service's orphan sweep (`keep` ids) and health
/// report (ADR 0007 section 6). Borrowed from the engine, so no allocation per event.
#[derive(Debug, Clone, Copy)]
pub struct OpenEventView<'a> {
    /// The camera.
    pub camera: &'a CameraId,
    /// The kind.
    pub kind: EventKind,
    /// The event id.
    pub id: EventId,
    /// Every source that was active at any time in the event.
    pub sources: EventSources,
    /// Wall-clock arrival of the first active signal.
    pub started_at: UnixMs,
}

/// When an event began, on the monotonic clock. The judge needs both (ADR 0017 section 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenTimes {
    /// When its first activity arrived.
    pub started: MonoMs,
    /// When the engine opened it: up to 40 s later if it had to wait for a token (rule 7).
    pub opened: MonoMs,
}

/// What the engine counted instead of doing (ADR 0007 section 4). Every field only grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct EngineCounters {
    /// `client_disconnect` signals rejected (it is a client-presence signal, not an event kind).
    pub dropped_client_disconnect: u64,
    /// Signals, and `Analysis` inputs, for a new key past [`MAX_ENGINE_KEYS`].
    pub dropped_keys: u64,
    /// Pending opens created because the bucket had no token (`events_pending_opens`).
    pub pending_opens: u64,
    /// New activities merged into the newest pending entry because four were already waiting
    /// (`events_coalesced_opens`).
    pub coalesced_opens: u64,
    /// Pending opens discarded by `Shutdown`.
    pub discarded_pending: u64,
    /// Latches set by a `max_duration` close; the service logs each at `warn` (rule 5). A filtered
    /// event sets none; one that is filtered later has been counted.
    pub latches_set: u64,
    /// Opens refused because the id space is exhausted (the first id was near `i64::MAX`).
    pub dropped_ids_exhausted: u64,
    /// Transitions the model refused to build; an engine bug, so it must stay 0.
    pub invalid_transitions: u64,
    /// Verdicts for an event the engine does not hold: unknown, of another camera, or closed 30 s
    /// ago or earlier.
    pub verdicts_unknown_event: u64,
    /// Verdicts for an open event of a kind other than `motion`.
    pub verdicts_wrong_kind: u64,
    /// Verdicts that [`Verdict::may_become`] does not allow, such as anything after `Real`.
    pub verdicts_refused: u64,
    /// Closed events given up before their 30 s were over because the camera had too many; the open
    /// limit makes this impossible, so it must stay 0.
    pub kept_evicted: u64,
}

/// The event engine of ADR 0007 section 4; see the module documentation.
#[derive(Debug)]
pub struct Engine {
    pub(super) shared: Shared,
    pub(super) keys: BTreeMap<CameraId, BTreeMap<EventKind, KeyState>>,
    key_count: usize,
    /// One entry per key with a deadline: `(deadline mono, camera, kind)`.
    pub(super) deadlines: BTreeSet<(u64, CameraId, EventKind)>,
    /// The largest monotonic time seen: the engine's own clock.
    last: u64,
}

impl Engine {
    /// An engine with `policy`; the first event gets `first_id`, the next `first_id + 1`, and so on.
    #[must_use]
    pub fn new(policy: EnginePolicy, first_id: EventId) -> Self {
        Self {
            shared: Shared {
                policy,
                seq: 0,
                next_id: Some(first_id),
                counters: EngineCounters::default(),
            },
            keys: BTreeMap::new(),
            key_count: 0,
            deadlines: BTreeSet::new(),
            last: 0,
        }
    }

    /// What the engine counted instead of doing.
    #[must_use]
    pub fn counters(&self) -> EngineCounters {
        self.shared.counters
    }

    /// Number of `(camera, kind)` keys held (at most [`MAX_ENGINE_KEYS`]).
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.key_count
    }

    /// Number of keys with a deadline in the index; for the service's health report.
    #[must_use]
    pub fn scheduled(&self) -> usize {
        self.deadlines.len()
    }

    /// The events open right now, in `(camera, kind)` order. O(keys): for the service's orphan sweep
    /// and snapshots-by-construction in tests, not for the hot path.
    pub fn open_events(&self) -> impl Iterator<Item = OpenEventView<'_>> + '_ {
        self.keys.iter().flat_map(|(camera, kinds)| {
            kinds.iter().filter_map(move |(kind, k)| {
                k.ev.as_ref().map(|e| OpenEventView {
                    camera,
                    kind: *kind,
                    id: e.id,
                    sources: e.seen,
                    started_at: e.started,
                })
            })
        })
    }

    /// The latched `(camera, kind, source)` triples (rule 5), for the health report. O(keys).
    pub fn latched(&self) -> impl Iterator<Item = (&CameraId, EventKind, EventSource)> + '_ {
        self.keys.iter().flat_map(|(cam, kinds)| {
            kinds.iter().flat_map(move |(kind, k)| {
                EventSource::ALL
                    .into_iter()
                    .filter(move |s| k.latched & s.source_bit() != 0)
                    .map(move |s| (cam, *kind, s))
            })
        })
    }

    /// Feeds one input; the step's transitions are appended to `out` in deadline order, then the
    /// input's own. At most 8 transitions per key plus 8 (ADR 0007 section 4, "Step bound"), and with
    /// verdict inputs 22 more per `motion` key: one `None` for each of its 14 kept events, the open one
    /// and the 4 pending opens, and 3 for the event that follows a filtered one at `max_open`. Never panics and never blocks.
    pub fn step(&mut self, input: EngineInput, out: &mut Vec<Transition>) {
        match input {
            EngineInput::Signal(sig) => self.signal(&sig, out),
            EngineInput::Lost { camera, source, at } => self.lost(&camera, source, at, out),
            EngineInput::Tick(at) => {
                let m = self.advance(at);
                self.expire(at.wall, m, out);
            }
            EngineInput::Analysis { camera, at } => self.analysis(&camera, at, out),
            EngineInput::Judged {
                id,
                camera,
                verdict,
                complete,
                at,
            } => {
                let word = Word::Judged { verdict, complete };
                self.judged(id, &camera, word, at, out);
            }
            EngineInput::FilterOff { id, camera, at } => {
                self.judged(id, &camera, Word::FilterOff, at, out);
            }
            EngineInput::VideoArrives { camera, at } => self.video_arrives(&camera, at, out),
            EngineInput::JudgeEnded { camera, at } => self.judge_ended(&camera, at, out),
            EngineInput::Shutdown(at) => self.shutdown(at, out),
        }
    }

    /// The engine clock after an input at `at`: monotonic, an earlier mono counts as `last`.
    pub(super) fn advance(&mut self, at: Arrival) -> u64 {
        self.last = at.mono.as_millis().max(self.last);
        self.last
    }

    /// Creates the key if it is new; past [`MAX_ENGINE_KEYS`] it is counted instead.
    pub(super) fn ensure_key(&mut self, camera: &CameraId, kind: EventKind) {
        let known = self
            .keys
            .get(camera)
            .is_some_and(|kinds| kinds.contains_key(&kind));
        if known {
            return;
        }
        if self.key_count >= MAX_ENGINE_KEYS {
            let c = &mut self.shared.counters;
            c.dropped_keys = c.dropped_keys.saturating_add(1);
            return;
        }
        self.keys
            .entry(camera.clone())
            .or_default()
            .insert(kind, KeyState::new(self.shared.policy.burst));
        self.key_count = self.key_count.saturating_add(1);
    }

    fn signal(&mut self, sig: &RawSignal, out: &mut Vec<Transition>) {
        if !sig.kind.is_event_kind() {
            let c = &mut self.shared.counters;
            c.dropped_client_disconnect = c.dropped_client_disconnect.saturating_add(1);
            return;
        }
        let m = self.advance(sig.at);
        let wall = sig.at.wall;
        self.expire(wall, m, out);
        self.ensure_key(&sig.camera, sig.kind);
        if let Some(k) = self
            .keys
            .get_mut(&sig.camera)
            .and_then(|kinds| kinds.get_mut(&sig.kind))
        {
            let who = Who {
                camera: &sig.camera,
                kind: sig.kind,
            };
            match sig.state {
                SignalState::Active => self.shared.active(out, who, k, sig.source, wall, m),
                SignalState::Inactive => self.shared.inactive(k, sig.source, wall, m),
                SignalState::Pulse => {
                    self.shared.active(out, who, k, sig.source, wall, m);
                    self.shared.inactive(k, sig.source, wall, m);
                }
            }
            sync(&mut self.deadlines, &self.shared, &sig.camera, sig.kind, k);
        }
        self.expire(wall, m, out);
    }

    fn lost(
        &mut self,
        camera: &CameraId,
        source: EventSource,
        at: Arrival,
        out: &mut Vec<Transition>,
    ) {
        let m = self.advance(at);
        self.expire(at.wall, m, out);
        if let Some(kinds) = self.keys.get_mut(camera) {
            for (kind, k) in kinds.iter_mut() {
                let who = Who {
                    camera,
                    kind: *kind,
                };
                self.shared.lost(out, who, k, source, at.wall, m);
                sync(&mut self.deadlines, &self.shared, camera, *kind, k);
            }
        }
        self.expire(at.wall, m, out);
    }

    fn shutdown(&mut self, at: Arrival, out: &mut Vec<Transition>) {
        let m = self.advance(at);
        self.expire(at.wall, m, out);
        for (camera, kinds) in &mut self.keys {
            for (kind, k) in kinds.iter_mut() {
                let who = Who {
                    camera,
                    kind: *kind,
                };
                self.shared.stop_analysis(out, who, k, at.wall, m);
                self.shared
                    .close(out, who, k, at.wall.as_i64(), EndReason::Restart, m);
                k.kept.clear(); // the one just closed: no verdict will come
                let dropped = u64::try_from(k.pending.len()).unwrap_or(u64::MAX);
                self.shared.counters.discarded_pending = self
                    .shared
                    .counters
                    .discarded_pending
                    .saturating_add(dropped);
                k.pending.clear();
                k.active = 0;
                k.scheduled = None;
            }
        }
        self.deadlines.clear();
    }

    /// Fires every deadline at or before `m`, each at its own instant, in deadline order. `wall` is the
    /// wall time of the input that brought the engine to `m`.
    pub(super) fn expire(&mut self, wall: UnixMs, m: u64, out: &mut Vec<Transition>) {
        let max_open = self.shared.max_open_ms();
        while let Some((d, camera, kind)) = self.deadlines.first().cloned() {
            if d > m {
                break;
            }
            // Pop unconditionally and re-derive the key's own deadline: a stale entry can then neither
            // fire early nor loop (ERR-1); `sync` re-registers whatever the key now waits for.
            self.deadlines.pop_first();
            let Some(k) = self
                .keys
                .get_mut(&camera)
                .and_then(|kinds| kinds.get_mut(&kind))
            else {
                continue;
            };
            k.scheduled = None;
            if let Some((due_at, due)) = k.due(max_open).filter(|(due_at, _)| *due_at <= m) {
                let who = Who {
                    camera: &camera,
                    kind,
                };
                let due_wall =
                    (!is_clamp(wall)).then(|| wall_before(wall, m.saturating_sub(due_at)));
                self.shared.on_due(out, who, k, (due_wall, due_at), due);
            }
            sync(&mut self.deadlines, &self.shared, &camera, kind, k);
        }
    }
}

/// Registers the key's earliest deadline in the index, replacing the one it had.
pub(super) fn sync(
    deadlines: &mut BTreeSet<(u64, CameraId, EventKind)>,
    shared: &Shared,
    camera: &CameraId,
    kind: EventKind,
    k: &mut KeyState,
) {
    let want = k.due(shared.max_open_ms()).map(|(d, _)| d);
    if want == k.scheduled {
        return;
    }
    if let Some(old) = k.scheduled {
        deadlines.remove(&(old, camera.clone(), kind));
    }
    if let Some(new) = want {
        deadlines.insert((new, camera.clone(), kind));
    }
    k.scheduled = want;
}

#[cfg(test)]
#[path = "engine_harness_tests.rs"]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod harness;

#[cfg(test)]
#[path = "engine_oracle_tests.rs"]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod oracle;

#[cfg(test)]
#[path = "engine_tests.rs"]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod tests;

#[cfg(test)]
#[path = "engine_prop_tests.rs"]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod prop_tests;

#[cfg(test)]
#[path = "engine_verdict_tests.rs"]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod verdict_tests;

#[cfg(test)]
#[path = "engine_complete_tests.rs"]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod complete_tests;

#[cfg(test)]
#[path = "engine_verdict_prop_tests.rs"]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod verdict_prop_tests;

#[cfg(test)]
#[path = "engine_filter_off_tests.rs"]
mod filter_off_tests;
