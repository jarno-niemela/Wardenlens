//! One task per `(camera, channel)` event source (ADR 0007 section 6): reads the source and sends
//! each item to the engine's intake with `send().await`, so a full intake pauses this source and
//! nothing else. A source's failure ends this task only: it shares no lock and no channel end with
//! the camera's recorder, live hub or sub session (failure isolation), and its errors are logged
//! by camera id, with the cause kind and never a host, URL or credential (SEC-6).
//!
//! The drivers reconnect themselves, so `next` returns `Err` only for a permanent failure; the
//! task then reports the source as ended so the engine closes what it had open from it.
//!
//! However the task ends (short of a panic or an abort), the source is closed last, so a camera
//! that has a logout gets it on a clean stop.

use tokio::sync::mpsc;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{EventSource, SourceItem};
use wardenlens_core::time::{DurationMs, MonoMs, MonotonicClock};
use wardenlens_ingest::CancelToken;

use super::driver::EventDriver;
use super::engine_task::Item;

/// The least time between two log lines about one source's outage.
const LOG_EVERY: DurationMs = DurationMs::from_secs(60);

/// Decides which `Lost` lines are logged: the first, then at most one per [`LOG_EVERY`], with the
/// count of those held back.
#[derive(Debug, Default)]
pub(crate) struct OutageLog {
    last: Option<MonoMs>,
    held: u32,
}

impl OutageLog {
    /// `Some(held_back)` when a `Lost` at `now` is to be logged.
    pub(crate) fn admit(&mut self, now: MonoMs) -> Option<u32> {
        match self.last {
            Some(last) if now >= last && now.saturating_duration_since(last) < LOG_EVERY => {
                self.held = self.held.saturating_add(1);
                None
            }
            _ => {
                self.last = Some(now);
                Some(std::mem::take(&mut self.held))
            }
        }
    }
}

/// Reads `source` until `cancel` fires, the intake closes or the source fails for good, then
/// closes it.
pub(crate) async fn run<E: EventDriver, M: MonotonicClock>(
    mut source: E,
    of: (CameraId, EventSource),
    intake: mpsc::Sender<Item>,
    cancel: CancelToken,
    mono: M,
) {
    forward(&mut source, of, intake, cancel, mono).await;
    source.close().await;
}

async fn forward<E: EventDriver, M: MonotonicClock>(
    source: &mut E,
    (camera, channel): (CameraId, EventSource),
    intake: mpsc::Sender<Item>,
    cancel: CancelToken,
    mono: M,
) {
    let mut log = OutageLog::default();
    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            next = source.next() => next,
        };
        let item = match next {
            Ok(item) => item,
            Err(e) => {
                tracing::error!(camera = %camera, error = %e, "event source ended; its events stay closed until the service restarts");
                let ended = Item::Ended {
                    camera,
                    source: channel,
                };
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {}
                    _ = intake.send(ended) => {}
                }
                return;
            }
        };
        match &item {
            SourceItem::Lost { .. } => {
                if let Some(held) = log.admit(mono.now()) {
                    tracing::warn!(camera = %camera, held_back = held, "event source lost; reconnecting");
                }
            }
            SourceItem::Connected { .. } => {
                tracing::info!(camera = %camera, "event source connected");
            }
            _ => {}
        }
        let sent = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            sent = intake.send(Item::Source(item)) => sent,
        };
        if sent.is_err() {
            return;
        }
    }
}
