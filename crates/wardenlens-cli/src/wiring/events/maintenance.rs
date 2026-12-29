//! The maintenance task: the heartbeat, the orphan sweep and retention (ADR 0007 sections 5, 6
//! and 8). Separate from the batch writer so that a long retention run never delays a batch: each
//! prune and sweep statement takes its own lock acquisition inside the store, and a row is
//! protected from the sweep by the hub's `keep` (open, queued and in flight, read in one
//! acquisition) whichever task is writing.
//!
//! * **Heartbeat** every [`TOUCH_EVERY`]: raises `updated_at` of every open event, so a crash costs
//!   at most that much end-time accuracy (the sweep closes a row not touched for 90 s).
//! * **Orphan sweep** every [`SWEEP_EVERY`]: closes open rows that nothing holds any more as
//!   `abandoned`.
//! * **Retention on the storage tick.** The storage loop publishes a snapshot after every tick
//!   (the segment deletions of recording retention happen there); each such change runs the event
//!   retention rules (rule 1 follows the oldest remaining segment of each camera), at most once per
//!   [`PRUNE_EVERY`] (the first at once).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior};
use wardenlens_core::events::{EventStore, PrunePolicy};
use wardenlens_core::storage::StorageSnapshot;
use wardenlens_core::time::Clock;
use wardenlens_ingest::CancelToken;

use super::after;
use super::hub::Hub;
use super::wall_ms;

/// The heartbeat of the open events.
pub(crate) const TOUCH_EVERY: Duration = Duration::from_secs(30);
/// The orphan sweep.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// The least time between two retention runs.
pub(crate) const PRUNE_EVERY: Duration = Duration::from_secs(300);

/// The maintenance cadence.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cadence {
    pub(crate) touch: Duration,
    pub(crate) sweep: Duration,
    pub(crate) prune: Duration,
    pub(crate) policy: PrunePolicy,
}

impl Default for Cadence {
    fn default() -> Self {
        Self {
            touch: TOUCH_EVERY,
            sweep: SWEEP_EVERY,
            prune: PRUNE_EVERY,
            policy: PrunePolicy::default(),
        }
    }
}

/// Awaits `call` unless `stop` fires first (`None`): a store call in progress at the stop is
/// dropped, so a long retention run, sweep or heartbeat never holds the service's stop. The store's
/// bulk calls take one lock acquisition per statement, so dropping one between statements leaves
/// nothing half done; the next run plans afresh.
async fn until_stop<F: std::future::Future>(stop: &CancelToken, call: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = stop.cancelled() => None,
        r = call => Some(r),
    }
}

/// Runs until `stop` fires; a store call in progress is abandoned at once and no step of a longer
/// plan (the heartbeat's chunks, a prune's statements) starts after it.
pub(crate) async fn run<S, W>(
    store: Arc<S>,
    hub: Arc<Hub>,
    wall: W,
    mut storage: watch::Receiver<StorageSnapshot>,
    cadence: Cadence,
    stop: CancelToken,
) where
    S: EventStore + Send + Sync + 'static,
    W: Clock,
{
    let mut touch = tokio::time::interval_at(after(cadence.touch), cadence.touch);
    touch.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut sweep = tokio::time::interval_at(after(cadence.sweep), cadence.sweep);
    sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_prune: Option<Instant> = None;
    let mut storage_open = true;
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => return,
            _ = touch.tick() => {
                let ids = hub.open_ids();
                for chunk in ids.chunks(wardenlens_index::MAX_EVENT_IDS) {
                    let Some(done) = until_stop(&stop, store.touch(chunk, wall_ms(&wall))).await else {
                        return;
                    };
                    if let Err(e) = done {
                        tracing::warn!(error = %e, "the event heartbeat failed; it is retried at the next beat");
                    }
                }
            }
            _ = sweep.tick() => {
                let keep = hub.keep_ids();
                let Some(done) = until_stop(&stop, store.sweep_orphans(&keep, wall_ms(&wall))).await else {
                    return;
                };
                match done {
                    Ok(0) => {}
                    Ok(n) => tracing::warn!(closed = n, "the orphan sweep closed events nothing was holding open"),
                    Err(e) => tracing::warn!(error = %e, "the event orphan sweep failed; it is retried at the next sweep"),
                }
            }
            changed = storage.changed(), if storage_open => {
                if changed.is_err() {
                    storage_open = false;
                    continue;
                }
                let due = last_prune.is_none_or(|at| at.elapsed() >= cadence.prune);
                if due {
                    last_prune = Some(Instant::now());
                    let Some(done) = until_stop(&stop, store.prune(&cadence.policy, wall_ms(&wall))).await else {
                        return;
                    };
                    match done {
                        Ok(r) => tracing::debug!(
                            filtered = r.filtered,
                            recording_rule = r.recording_rule,
                            camera_cap = r.camera_cap,
                            backstop = r.backstop,
                            "event retention ran"
                        ),
                        Err(e) => tracing::warn!(error = %e, "event retention failed; it is retried after the next storage tick"),
                    }
                }
            }
        }
    }
}
