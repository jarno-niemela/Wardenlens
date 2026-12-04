//! The change feed of the event socket: what the camera and storage ports say, diffed into
//! `camera_health` and `storage_alert` messages and broadcast to every socket (ADR 0007
//! section 9).
//!
//! The ports are pull-only (`CameraStatus::status`, `StorageStatus::snapshot`), so one poller
//! per process reads them every [`POLL_EVERY`], and every socket also reads them once when it
//! connects (so a connect snapshot is never older than the connect). All state lives in
//! [`HubState`], a plain value the poll applies observations to, so the diff is tested without a
//! runtime. The poll and the subscribe both take the state's one `std` lock, with no `.await`
//! held across it: a socket's snapshot and its subscription are taken together, so no change can
//! fall between them (the property the ADR asks of the event snapshot too).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use wardenlens_core::camera::{CameraDirectory, CameraStatus, LinkState, LinkStatus};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, TierStatus};

use super::message::{
    ArchiveAlert, CameraHealth, CameraState, Outbound, StorageAlert, TierAlert, encode,
};
use super::shutdown::ShutdownSignal;
use super::slots::Slots;
use crate::cameras::{CameraPorts, FailureKindDto, failure_kind_dto};
use crate::storage::{
    ArchiveStateDto, TickErrorDto, UnavailableCauseDto, archive_state, error_dto,
};

/// One in this many port failures and timeouts is logged, so a port that stays down cannot fill
/// the log (the kind only, never data).
const LOG_EVERY: u64 = 64;
/// The ports are read this often.
pub(super) const POLL_EVERY: Duration = Duration::from_secs(1);
/// One read of one port may take this long; each port has its own bound, so a hung camera port
/// does not silence the storage state (and the other way round).
pub(super) const POLL_TIMEOUT: Duration = Duration::from_secs(2);
/// The feed's default capacity, in messages (ADR 0007 section 9 "Lag").
pub(super) const DEFAULT_FEED_CAPACITY: usize = 4096;

/// One message, already encoded: what the feed carries.
pub(super) type Frame = Arc<str>;

/// One camera as last observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CameraView {
    pub(super) state: CameraState,
    pub(super) since: Option<i64>,
    pub(super) error_kind: Option<FailureKindDto>,
    pub(super) attempts: Option<u32>,
}

impl CameraView {
    /// Whether `other` is the same state for the purpose of a push: the coarse state and, while
    /// degraded, the failure kind. `since` follows the coarse state and `attempts` counts up
    /// within it, so neither pushes alone.
    fn same_state(&self, other: &Self) -> bool {
        self.state == other.state && self.error_kind == other.error_kind
    }

    pub(super) fn from_link(status: Option<LinkStatus>) -> Self {
        let Some(status) = status else {
            return Self {
                state: CameraState::Unsupervised,
                since: None,
                error_kind: None,
                attempts: None,
            };
        };
        let (state, error_kind) = match status.state {
            LinkState::Streaming => (CameraState::Streaming, None),
            LinkState::Connecting => (CameraState::Connecting, None),
            LinkState::Backoff => (CameraState::Backoff, None),
            LinkState::Degraded(kind) => (CameraState::Degraded, Some(failure_kind_dto(kind))),
        };
        Self {
            state,
            since: Some(status.since.as_unix_millis()),
            error_kind,
            attempts: Some(status.attempts),
        }
    }
}

/// The storage state as last observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StorageView {
    pub(super) hot: TierAlert,
    pub(super) archive: ArchiveAlert,
    pub(super) last_error: Option<TickErrorDto>,
}

/// What a push is decided on: the thresholds and the archive's state, never the free-space
/// numbers (they change on every tick).
#[derive(Debug, PartialEq, Eq)]
struct StorageKey {
    hot_below: Option<bool>,
    archive_below: Option<bool>,
    archive_state: ArchiveStateDto,
    archive_cause: Option<UnavailableCauseDto>,
    last_error: Option<TickErrorDto>,
}

impl StorageView {
    fn key(&self) -> StorageKey {
        StorageKey {
            hot_below: self.hot.below_floor,
            archive_below: self.archive.tier.below_floor,
            archive_state: self.archive.state,
            archive_cause: self.archive.unavailable_cause,
            last_error: self.last_error,
        }
    }

    pub(super) fn from_snapshot(s: &StorageSnapshot) -> Self {
        let (state, cause) = archive_state(s);
        Self {
            hot: tier_alert(&s.hot),
            archive: ArchiveAlert {
                tier: tier_alert(&s.archive),
                state,
                unavailable_cause: cause,
            },
            last_error: s.last_error.map(error_dto),
        }
    }
}

fn tier_alert(t: &TierStatus) -> TierAlert {
    TierAlert {
        below_floor: t.volume.map(|v| v.below_floor()),
        free_percent: t.volume.map(|v| v.free_percent()),
        min_free_percent: t.min_free_percent,
    }
}

/// Everything the hub knows, and the feed it announces changes on.
#[derive(Debug, Default)]
pub(super) struct HubState {
    cameras: BTreeMap<String, CameraView>,
    storage: Option<StorageView>,
    /// Created by the first subscriber, with the capacity its settings name.
    feed: Option<broadcast::Sender<Frame>>,
}

impl HubState {
    /// Applies one observation of every camera (`None`: the directory could not be read, so
    /// nothing is concluded) and returns the transitions in a fixed order: changed or new
    /// cameras by id, then removed ones by id.
    pub(super) fn apply_cameras(
        &mut self,
        observed: Option<Vec<(String, CameraView)>>,
    ) -> Vec<Outbound> {
        let Some(observed) = observed else {
            return Vec::new();
        };
        let mut seen: BTreeMap<String, CameraView> = BTreeMap::new();
        for (id, view) in observed {
            seen.insert(id, view);
        }
        let mut out = Vec::new();
        for (id, view) in &seen {
            let changed = self
                .cameras
                .get(id)
                .is_none_or(|known| !known.same_state(view));
            // Always refresh `since` and `attempts` so a snapshot is current, but push only a
            // changed state.
            self.cameras.insert(id.clone(), *view);
            if changed {
                out.push(camera_message(false, id, view));
            }
        }
        let gone: Vec<String> = self
            .cameras
            .keys()
            .filter(|id| !seen.contains_key(*id))
            .cloned()
            .collect();
        for id in gone {
            self.cameras.remove(&id);
            let removed = CameraView {
                state: CameraState::Removed,
                since: None,
                error_kind: None,
                attempts: None,
            };
            out.push(camera_message(false, &id, &removed));
        }
        out
    }

    /// Applies one observation of the storage state (`None`: unreadable, nothing concluded) and
    /// returns the transition, if the thresholds or the archive state changed.
    pub(super) fn apply_storage(&mut self, observed: Option<StorageView>) -> Option<Outbound> {
        let view = observed?;
        let changed = self
            .storage
            .as_ref()
            .is_none_or(|known| known.key() != view.key());
        self.storage = Some(view);
        if !changed {
            return None;
        }
        Some(storage_message(false, &view))
    }

    /// The current state as messages: every camera, then the storage state.
    pub(super) fn snapshot(&self) -> Vec<Outbound> {
        let mut out: Vec<Outbound> = self
            .cameras
            .iter()
            .map(|(id, view)| camera_message(true, id, view))
            .collect();
        if let Some(view) = &self.storage {
            out.push(storage_message(true, view));
        }
        out
    }
}

fn camera_message(snapshot: bool, id: &str, view: &CameraView) -> Outbound {
    Outbound::CameraHealth(CameraHealth {
        snapshot,
        camera: id.to_owned(),
        state: view.state,
        since: view.since,
        error_kind: view.error_kind,
        attempts: view.attempts,
    })
}

fn storage_message(snapshot: bool, view: &StorageView) -> Outbound {
    Outbound::StorageAlert(StorageAlert {
        snapshot,
        hot: view.hot,
        archive: view.archive,
        last_error: view.last_error,
    })
}

/// Encodes a message for the feed; a message that cannot be encoded is logged (the cause only)
/// and dropped, never half sent.
fn frame(message: &Outbound) -> Option<Frame> {
    match encode(message) {
        Ok(text) => Some(Frame::from(text)),
        Err(error) => {
            tracing::error!(%error, "an event socket message could not be encoded");
            None
        }
    }
}

/// A subscription and the snapshot taken with it.
pub(super) struct Joined {
    pub(super) feed: broadcast::Receiver<Frame>,
    pub(super) snapshot: Vec<Frame>,
}

/// The shared state of every event socket: the ports it reads, the caps, the feed.
pub(crate) struct Hub<D, C, T> {
    cameras: Arc<CameraPorts<D, C>>,
    storage: Arc<T>,
    state: Mutex<HubState>,
    /// One poll at a time, so an older observation can never be applied after a newer one.
    poll: tokio::sync::Mutex<()>,
    poller: AtomicBool,
    /// Failures and timeouts of the ports, counted for the sampled log lines.
    failures: AtomicU64,
    timeouts: AtomicU64,
    /// Connecting sockets that gave up waiting for the poll (the sampled log's counter).
    connect_timeouts: AtomicU64,
    pub(super) slots: Arc<Slots>,
    /// `None` when the random source failed: the route then refuses to upgrade.
    pub(super) epoch: Option<String>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<D, C, T> Hub<D, C, T>
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    pub(crate) fn new(cameras: Arc<CameraPorts<D, C>>, storage: Arc<T>) -> Arc<Self> {
        Self::with_epoch(cameras, storage, super::message::new_epoch())
    }

    pub(super) fn with_epoch(
        cameras: Arc<CameraPorts<D, C>>,
        storage: Arc<T>,
        epoch: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cameras,
            storage,
            state: Mutex::new(HubState::default()),
            poll: tokio::sync::Mutex::new(()),
            poller: AtomicBool::new(false),
            failures: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            connect_timeouts: AtomicU64::new(0),
            slots: Arc::new(Slots::default()),
            epoch,
        })
    }

    /// Reads both ports once, each under its own bound, and broadcasts what changed. A port that
    /// fails or times out concludes nothing: its last state stays, and the failure is counted and
    /// logged (sampled).
    pub(super) async fn poll_once(&self) {
        let _one_at_a_time = self.poll.lock().await;
        let cameras = self.bounded("camera", self.observe_cameras()).await;
        let storage = self.bounded("storage", self.observe_storage()).await;
        let mut state = locked(&self.state);
        let mut changes = state.apply_cameras(cameras);
        changes.extend(state.apply_storage(storage));
        if let Some(feed) = &state.feed {
            for change in &changes {
                if let Some(frame) = frame(change) {
                    // No receiver is not an error: nobody is connected.
                    let _ = feed.send(frame);
                }
            }
        }
    }

    /// `read` under [`POLL_TIMEOUT`]; a timeout is `None` and logged (sampled), like a failure.
    async fn bounded<R>(
        &self,
        port: &'static str,
        read: impl Future<Output = Option<R>>,
    ) -> Option<R> {
        match tokio::time::timeout(POLL_TIMEOUT, read).await {
            Ok(Some(r)) => Some(r),
            Ok(None) => {
                if sampled(&self.failures) {
                    tracing::warn!(port, "an event socket port could not be read (sampled)");
                }
                None
            }
            Err(_) => {
                if sampled(&self.timeouts) {
                    tracing::warn!(port, "an event socket port read timed out (sampled)");
                }
                None
            }
        }
    }

    /// Logs (sampled) that a connecting socket gave up waiting for the poll and used the last
    /// completed one.
    pub(super) fn connect_poll_timed_out(&self) {
        if sampled(&self.connect_timeouts) {
            tracing::warn!(
                "a connecting event socket did not get a fresh poll; its snapshot is the last one (sampled)"
            );
        }
    }

    async fn observe_cameras(&self) -> Option<Vec<(String, CameraView)>> {
        let cameras = self.cameras.directory.list().await.ok()?;
        let mut out = Vec::with_capacity(cameras.len());
        for camera in &cameras {
            let status = self.cameras.status.status(camera.id()).await;
            out.push((
                camera.id().as_str().to_owned(),
                CameraView::from_link(status),
            ));
        }
        Some(out)
    }

    async fn observe_storage(&self) -> Option<StorageView> {
        let snapshot = self.storage.snapshot().await.ok()?;
        Some(StorageView::from_snapshot(&snapshot))
    }

    /// How many connecting sockets gave up waiting for the poll so far (tests).
    #[cfg(test)]
    pub(super) fn connect_timeout_count(&self) -> u64 {
        self.connect_timeouts.load(Ordering::Relaxed)
    }

    /// Sockets subscribed to the feed now.
    pub(super) fn subscribers(&self) -> usize {
        locked(&self.state)
            .feed
            .as_ref()
            .map_or(0, broadcast::Sender::receiver_count)
    }

    /// Subscribes and takes the snapshot together, under the one lock; the feed is created with
    /// `capacity` by the first subscriber.
    pub(super) fn join(&self, capacity: usize) -> Joined {
        let mut state = locked(&self.state);
        let feed = state
            .feed
            .get_or_insert_with(|| broadcast::channel(capacity.max(1)).0)
            .subscribe();
        let snapshot = state.snapshot().iter().filter_map(frame).collect();
        Joined { feed, snapshot }
    }

    /// Starts the poller unless one runs (returns its handle when it started one). It stops when
    /// the hub is dropped (it holds only a `Weak`), when `shutdown` fires, or when no socket is
    /// subscribed any more; the next [`Hub::ensure_poller`] after a socket joins restarts it. Call
    /// it **after** [`Hub::join`], so the poller can never see the new subscriber missing.
    pub(super) fn ensure_poller(
        self: &Arc<Self>,
        mut shutdown: ShutdownSignal,
    ) -> Option<JoinHandle<()>> {
        if self.poller.swap(true, Ordering::AcqRel) {
            return None;
        }
        let hub = Arc::downgrade(self);
        Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(POLL_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // The first tick is immediate; the connecting socket polled just before this.
            tick.tick().await;
            loop {
                let stop = tokio::select! {
                    biased;
                    () = shutdown.fired() => true,
                    _ = tick.tick() => false,
                };
                let Some(hub) = hub.upgrade() else { return };
                if stop {
                    hub.poller.store(false, Ordering::Release);
                    return;
                }
                if !hub.keep_polling() {
                    return;
                }
                hub.poll_once().await;
            }
        }))
    }

    /// Whether the poller should run another round. With no subscriber it clears its flag and
    /// looks again: a socket that joined in between either sees the flag clear (and starts a new
    /// poller) or is seen here (and this one carries on); one of them always runs.
    fn keep_polling(&self) -> bool {
        if self.subscribers() > 0 {
            return true;
        }
        self.poller.store(false, Ordering::Release);
        // A subscriber that arrived after the first look: take the flag back, unless that
        // socket's own `ensure_poller` already started a replacement.
        self.subscribers() > 0 && !self.poller.swap(true, Ordering::AcqRel)
    }

    /// Drops the feed's sender, so every subscriber sees it closed (tests).
    #[cfg(test)]
    pub(super) fn close_feed(&self) {
        locked(&self.state).feed = None;
    }

    /// The current state as encoded messages, without subscribing (tests).
    #[cfg(test)]
    pub(super) fn snapshot_now(&self) -> Vec<Outbound> {
        locked(&self.state).snapshot()
    }
}

/// True for the first of every [`LOG_EVERY`] events counted on `counter`.
pub(super) fn sampled(counter: &AtomicU64) -> bool {
    counter
        .fetch_add(1, Ordering::Relaxed)
        .checked_rem(LOG_EVERY)
        == Some(0)
}
