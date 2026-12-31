//! Tests of the event service (ticket #315): the queue, the hub, the pump, the engine task, the
//! writer, the maintenance task and the whole service, against fakes, with tokio's paused time and
//! injected clocks (TEST-5): nothing here sleeps for real or touches a network.

#![expect(
    clippy::arithmetic_side_effects,
    reason = "tests: small bounded synthetic values"
)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource,
    EventSources, EventStore, PrunePolicy, PruneReport, RawSignal, SignalState, Transition,
};
use wardenlens_core::time::{MonoMs, UnixMs};

use super::*;

mod adv_315_r2;
mod adversary_819;
mod bench;
mod engine;
mod hub;
mod judges;
mod maintenance;
mod pump;
mod queue;
mod review;
mod service;
mod startup;
mod writer;

/// 2023-11-14, inside the schema's bounds.
pub(super) const T0: i64 = 1_700_000_000_000;

pub(super) fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

pub(super) fn eid(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

pub(super) fn ms(n: i64) -> UnixMs {
    UnixMs::new(n).unwrap()
}

/// An event; `end` is `Some((end_ms, reason))` for a closed one.
pub(super) fn ev(id: u64, camera: &str, start: i64, end: Option<(i64, EndReason)>) -> Event {
    let (end, updated) = match end {
        None => (EventEnd::Open, start),
        Some((at, reason)) => (EventEnd::Closed { at: ms(at), reason }, at),
    };
    Event::new(EventParts {
        id: eid(id),
        camera: cam(camera),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: ms(start),
        end,
        updated_at: ms(updated),
        verdict: wardenlens_core::events::Verdict::None,
    })
    .unwrap()
}

pub(super) fn tr(seq: u64, change: Change, event: Event) -> Transition {
    Transition { seq, change, event }
}

pub(super) fn opened(seq: u64, id: u64) -> Transition {
    tr(seq, Change::Opened, ev(id, "cam-a", T0, None))
}

pub(super) fn updated(seq: u64, id: u64) -> Transition {
    tr(seq, Change::Updated, ev(id, "cam-a", T0, None))
}

pub(super) fn closed(seq: u64, id: u64) -> Transition {
    tr(
        seq,
        Change::Closed,
        ev(id, "cam-a", T0, Some((T0 + 1000, EndReason::Stopped))),
    )
}

/// A late verdict: an `Updated` of a closed event.
pub(super) fn late(seq: u64, id: u64) -> Transition {
    let mut parts = closed(seq, id).event.into_parts();
    parts.verdict = wardenlens_core::events::Verdict::Real;
    tr(seq, Change::Updated, Event::new(parts).unwrap())
}

pub(super) fn arrival(wall: i64, mono: u64) -> Arrival {
    Arrival {
        wall: ms(wall),
        mono: MonoMs::from_millis(mono),
    }
}

pub(super) fn signal(camera: &str, state: SignalState, wall: i64, mono: u64) -> RawSignal {
    RawSignal::new(
        cam(camera),
        EventKind::Motion,
        EventSource::Onvif,
        state,
        arrival(wall, mono),
    )
}

/// What the fake store does with the next write calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Ok,
    /// Every write fails transiently.
    Down,
    /// Every write waits forever.
    Stall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("fake store failure (permanent: {0})")]
pub(super) struct FakeError(pub(super) bool);

impl Fault for FakeError {
    fn is_permanent(&self) -> bool {
        self.0
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) mode: Option<Mode>,
    /// Failures still to hand out before the mode `Ok` applies (counted per call).
    pub(super) fail_next: u32,
    /// Ids whose write is refused for good.
    pub(super) permanent: Vec<EventId>,
    pub(super) rows: BTreeMap<EventId, Event>,
    /// Every `apply_batch`/`apply` call that reached the store: the ids of its entries.
    pub(super) calls: Vec<Vec<EventId>>,
    pub(super) touches: Vec<(Vec<EventId>, UnixMs)>,
    pub(super) sweeps: Vec<(Vec<EventId>, UnixMs)>,
    pub(super) prunes: u32,
    pub(super) recover_failures: u32,
    pub(super) recover_calls: u32,
    /// The `now` of each recovery.
    pub(super) recover_nows: Vec<UnixMs>,
    pub(super) recovered: u64,
    pub(super) seed: u64,
    /// The order in which the store saw things, for ordering tests.
    pub(super) log: Vec<String>,
}

/// An in-memory store with the monotonic upsert of ADR 0007 section 8.
#[derive(Default)]
pub(super) struct FakeStore(pub(super) Mutex<State>);

impl FakeStore {
    pub(super) fn with(f: impl FnOnce(&mut State)) -> Arc<Self> {
        let s = Self::default();
        f(&mut s.0.lock().unwrap());
        Arc::new(s)
    }

    pub(super) fn state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }

    pub(super) fn set_mode(&self, mode: Mode) {
        self.state(|s| s.mode = Some(mode));
    }

    pub(super) fn row(&self, id: u64) -> Option<Event> {
        self.state(|s| s.rows.get(&eid(id)).cloned())
    }

    fn upsert(s: &mut State, t: &Transition) {
        let incoming = t.event.clone();
        let merged = match s.rows.get(&incoming.id()) {
            Some(old) if !old.is_open() => old.clone(),
            _ => incoming,
        };
        s.rows.insert(merged.id(), merged);
    }

    /// The outcome of a write of `batch`; `None` means "stall forever".
    fn outcome(&self, batch: &[Transition]) -> Option<Result<(), FakeError>> {
        let mut s = self.0.lock().unwrap();
        s.calls.push(batch.iter().map(|t| t.event.id()).collect());
        if s.mode == Some(Mode::Stall) {
            return None;
        }
        if batch.iter().any(|t| s.permanent.contains(&t.event.id())) {
            return Some(Err(FakeError(true)));
        }
        if s.mode == Some(Mode::Down) {
            return Some(Err(FakeError(false)));
        }
        if s.fail_next > 0 {
            s.fail_next -= 1;
            return Some(Err(FakeError(false)));
        }
        for t in batch {
            Self::upsert(&mut s, t);
            let tag = match t.change {
                Change::Closed => "closed",
                _ => "open",
            };
            let reason = t.event.end_reason();
            s.log
                .push(format!("apply {} {tag} {reason:?}", t.event.id().get()));
        }
        Some(Ok(()))
    }
}

impl EventStore for FakeStore {
    type Error = FakeError;

    async fn apply(&self, t: &Transition) -> Result<(), FakeError> {
        match self.outcome(std::slice::from_ref(t)) {
            Some(r) => r,
            None => std::future::pending().await,
        }
    }

    async fn apply_batch<'a>(&'a self, batch: &'a [Transition]) -> Result<(), FakeError> {
        match self.outcome(batch) {
            Some(r) => r,
            None => std::future::pending().await,
        }
    }

    fn touch(
        &self,
        ids: &[EventId],
        at: UnixMs,
    ) -> impl Future<Output = Result<(), FakeError>> + Send {
        self.state(|s| s.touches.push((ids.to_vec(), at)));
        std::future::ready(Ok(()))
    }

    fn recover_open(&self, now: UnixMs) -> impl Future<Output = Result<u64, FakeError>> + Send {
        std::future::ready(self.state(|s| {
            s.recover_nows.push(now);
            s.recover_calls += 1;
            if s.recover_failures > 0 {
                s.recover_failures -= 1;
                return Err(FakeError(false));
            }
            s.log.push("recover".to_owned());
            Ok(s.recovered)
        }))
    }

    fn sweep_orphans(
        &self,
        keep: &[EventId],
        now: UnixMs,
    ) -> impl Future<Output = Result<u64, FakeError>> + Send {
        self.state(|s| s.sweeps.push((keep.to_vec(), now)));
        std::future::ready(Ok(0))
    }

    fn next_id(&self) -> impl Future<Output = Result<EventId, FakeError>> + Send {
        std::future::ready(Ok(self.state(|s| eid(s.seed.max(1)))))
    }

    fn prune(
        &self,
        _policy: &PrunePolicy,
        _now: UnixMs,
    ) -> impl Future<Output = Result<PruneReport, FakeError>> + Send {
        self.state(|s| s.prunes += 1);
        std::future::ready(Ok(PruneReport::default()))
    }
}

/// A scripted [`SignalSource`]: the test pushes items (or a permanent error); `next` waits.
pub(super) struct Scripted(pub(super) tokio::sync::mpsc::UnboundedReceiver<ScriptItem>);

pub(super) type ScriptItem = Result<SourceItem, SourceError>;

pub(super) fn scripted() -> (tokio::sync::mpsc::UnboundedSender<ScriptItem>, Scripted) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (tx, Scripted(rx))
}

impl EventDriver for Scripted {}

impl SignalSource for Scripted {
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        match self.0.recv().await {
            Some(r) => r,
            None => std::future::pending().await,
        }
    }
}

use wardenlens_core::events::{SourceError, SourceItem};

/// A wall clock the test moves.
pub(super) fn wall_clock(
    now: &Arc<AtomicU64>,
) -> impl Fn() -> wardenlens_core::time::Timestamp + Send + Sync + 'static {
    let now = Arc::clone(now);
    move || {
        wardenlens_core::time::Timestamp::from_unix_millis(
            i64::try_from(now.load(Ordering::SeqCst)).unwrap(),
        )
    }
}

/// The log lines written on this thread while the guard lives (the paused-time tests run on one
/// thread, so every task of the service logs here).
pub(super) struct Logs {
    buf: Arc<Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

#[derive(Clone)]
struct LogSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut v) = self.0.lock() {
            v.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for LogSink {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}

/// Starts capturing the log of this thread.
pub(super) fn capture_logs() -> Logs {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(LogSink(Arc::clone(&buf)))
        .with_ansi(false)
        .finish();
    Logs {
        buf,
        _guard: tracing::subscriber::set_default(subscriber),
    }
}

impl Logs {
    /// Everything logged so far.
    pub(super) fn text(&self) -> String {
        let bytes = self.buf.lock().map_or_else(|_| Vec::new(), |v| v.clone());
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Lets every ready task run (paused time: no time passes).
pub(super) async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}
