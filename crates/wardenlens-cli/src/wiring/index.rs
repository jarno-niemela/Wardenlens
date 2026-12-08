//! The one open index, shared by the recorders, the storage loop and the API.
//!
//! There is exactly one [`Index`] per process (a second one on the same file in one process would
//! close descriptors the first depends on, ADR 0005 section 5). It is not the process lock: that
//! is `wardenlens.lock`, taken in `commands::serve`; `Index::open`'s own `flock` is released after
//! the open. [`SharedIndex`] puts it behind a mutex and implements the core ports
//! on the handle: [`SegmentIndex`] for the recorders and the storage loop (each call is one
//! statement or transaction, so the lock is held briefly), and the two asynchronous read ports of
//! the API ([`SegmentLister`], [`TokenStore`]), which run on the blocking pool because SQLite
//! blocks (ADR 0005 section 4). Errors reach the API without detail (SEC-6).
//!
//! **Two kinds of caller, two types (#410, #420).** [`handles`] builds both from one
//! `Arc<IndexCell>`. [`BackgroundIndex`] is the only type that implements [`SegmentIndex`]: the
//! recorders, the storage tick, the mover and the reconciliation hold it, and each call waits on
//! the bare lock (`IndexCell::lock_background`). [`SharedIndex`] is what the API gets. It does
//! **not** implement `SegmentIndex` and cannot name the bare lock, so request code cannot take it
//! from a `spawn_blocking` either (a test pins this at compile time). **Every request-path index
//! access** goes through `IndexCell`'s helpers: one of ADR 0007 section 9's 16 lookup permits
//! (an unauthenticated caller only one of its 12, the other 4 are reserved), taken inside the
//! request's own deadline, moved into the closure and released inside it; then the timed lock
//! (ADR 0009 section 5.2) against the absolute deadline; then the work, under the scoped
//! busy timeout. A request that closes at once therefore leaves at most 16 closures, never one
//! per request (ADR 0009 section 7 rule 4). The downloads' segment row reaches the same helper
//! through `SegmentLookup` (a blocking read on the download's own thread, which
//! `MAX_DOWNLOADS` caps). A test scans this directory for what the types do not cover.

use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::time::Instant;

use wardenlens_core::camera::CameraId;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{
    IndexedSegment, SegmentCursor, SegmentId, SegmentIndex, SegmentListError, SegmentLister,
    SegmentPage, StoredSegment, Tier, TierTotals,
};
use wardenlens_core::time::{Timestamp, UnixMs};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_index::{Index, IndexError};
use wardenlens_storage::{LookupError, SegmentLookup};

use self::cell::{Caller, IndexCell, MonotonicClock, RealClock, Sleeper, ThreadSleeper};
pub(crate) use self::events::EventStoreError;

mod auth;
mod cell;
mod events;

#[cfg(test)]
mod tests;

#[cfg(test)]
use self::cell::{LockTimeout, lock_until};

/// A request-path index call that did not produce an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestError {
    /// The deadline passed before a permit or the lock was free: the route answers `503`.
    Unavailable,
    /// The closure panicked or the semaphore closed: the route answers `500`.
    Failed,
}

/// The request-path handle, cloneable. It holds nothing that can lock: the mutex is private to
/// [`cell`], and this type reaches it only through the permit and timed-lock helpers. It does not
/// implement [`SegmentIndex`].
#[derive(Clone)]
pub(crate) struct SharedIndex {
    cell: Arc<IndexCell>,
}

impl std::fmt::Debug for SharedIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedIndex { .. }")
    }
}

/// The background handle (the recorders, the storage tick, the mover, the reconciliation),
/// cloneable. The one implementor of [`SegmentIndex`]; every call takes the bare lock.
#[derive(Clone)]
pub(crate) struct BackgroundIndex {
    cell: Arc<IndexCell>,
}

impl std::fmt::Debug for BackgroundIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BackgroundIndex { .. }")
    }
}

/// The one index of the process as its two handles, built from the same cell.
pub(crate) fn handles(index: Index) -> (SharedIndex, BackgroundIndex) {
    with_timing(index, Arc::new(RealClock::new()), Arc::new(ThreadSleeper))
}

fn with_timing(
    index: Index,
    clock: Arc<dyn MonotonicClock>,
    sleeper: Arc<dyn Sleeper>,
) -> (SharedIndex, BackgroundIndex) {
    let cell = Arc::new(IndexCell::new(index, clock, sleeper));
    (
        SharedIndex {
            cell: Arc::clone(&cell),
        },
        BackgroundIndex { cell },
    )
}

impl SharedIndex {
    /// The one helper of every request-path index closure of an authenticated caller (SEC-10): see
    /// [`IndexCell::read`].
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(crate) async fn read<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.cell.read(Caller::Authenticated, work).await
    }

    /// The read of the authentication lookup itself, before the caller is known: it can never
    /// take the 4 permits reserved for authenticated callers.
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(crate) async fn read_preauth<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.cell.read(Caller::PreAuth, work).await
    }

    /// The request-path write (ADR 0009 section 7): see [`IndexCell::write`].
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(crate) async fn write<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Index) -> R + Send + 'static,
    {
        self.cell.write(work).await
    }
}

/// How often [`close`] looks again whether the last handle on the cell has gone.
const CLOSE_POLL: Duration = Duration::from_millis(5);

/// Ends the process's use of the index (a function, not a method of the pinned `impl SharedIndex`
/// of the SEC-10 scan, which is the request-path entries only): waits for the request-path closures
/// (`IndexCell::quiesce`, which sees the closures of `read` and `write` only) and so refuses
/// any later one, drops this handle, and waits until **every other** handle on the cell is
/// gone too, all by `until`. `true` means the cell, and so the [`Index`] and its descriptors,
/// has been dropped: the file can be opened afresh.
///
/// The other holders are the ones outside the permit window: a download thread that is
/// opening its file (the request files hold a [`SharedIndex`]), a camera set-up abandoned at
/// the stop (a [`BackgroundIndex`]), the detached login job, a connection or socket task the
/// router still runs. The wait is on a `Weak` of the cell, so none of them can be missed; it
/// is polled on tokio time ([`CLOSE_POLL`]), so a paused-time test moves it.
pub(crate) async fn close(index: SharedIndex, until: Instant) -> bool {
    let weak = Arc::downgrade(&index.cell);
    let drained = index
        .cell
        .quiesce(until.saturating_duration_since(Instant::now()))
        .await;
    drop(index);
    drained && gone(&weak, until).await
}

/// Waits until `cell` has no strong handle left, or `until`. The count is read again after the
/// last sleep, so a handle dropped just at `until` still counts.
async fn gone(cell: &Weak<IndexCell>, until: Instant) -> bool {
    loop {
        if cell.strong_count() == 0 {
            return true;
        }
        let now = Instant::now();
        if now >= until {
            return false;
        }
        let next = now.checked_add(CLOSE_POLL).unwrap_or(until);
        tokio::time::sleep_until(next.min(until)).await;
    }
}

/// The downloads' segment row (`StorageFiles::open_segment` calls it on its blocking thread).
impl SegmentLookup for SharedIndex {
    fn get(&self, id: SegmentId) -> Result<Option<IndexedSegment>, LookupError> {
        // One deadline per `open_segment`, shared by its re-read after `ENOENT`.
        let deadline = wardenlens_storage::scoped_budget(|| self.cell.read_deadline());
        self.cell
            .read_blocking_until(deadline, |index| index.get(id))
            .map_err(|e| match e {
                RequestError::Unavailable => LookupError::Unavailable,
                RequestError::Failed => LookupError::Failed,
            })?
            .map_err(|_| LookupError::Failed)
    }
}

impl SegmentIndex for BackgroundIndex {
    type Error = IndexError;

    fn insert(&mut self, record: &SegmentRecord, tier: Tier) -> Result<SegmentId, IndexError> {
        self.cell.lock_background().insert(record, tier)
    }

    fn get(&self, id: SegmentId) -> Result<Option<IndexedSegment>, IndexError> {
        self.cell.lock_background().get(id)
    }

    fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> Result<SegmentPage, IndexError> {
        self.cell
            .lock_background()
            .list(camera, from, to, limit, cursor)
    }

    fn set_tier(&mut self, id: SegmentId, tier: Tier) -> Result<(), IndexError> {
        self.cell.lock_background().set_tier(id, tier)
    }

    fn delete(&mut self, id: SegmentId) -> Result<(), IndexError> {
        self.cell.lock_background().delete(id)
    }

    fn oldest(
        &self,
        tier: Tier,
        after: Option<(Timestamp, SegmentId)>,
        n: usize,
    ) -> Result<Vec<StoredSegment>, IndexError> {
        self.cell.lock_background().oldest(tier, after, n)
    }

    fn newest(&self, tier: Tier) -> Result<Option<StoredSegment>, IndexError> {
        self.cell.lock_background().newest(tier)
    }

    fn bytes_by_tier(&self) -> Result<TierTotals, IndexError> {
        self.cell.lock_background().bytes_by_tier()
    }

    fn latest_started_at(&self, camera: &CameraId) -> Result<Option<UnixMs>, IndexError> {
        self.cell.lock_background().latest_started_at(camera)
    }
}

impl SegmentLister for SharedIndex {
    async fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> Result<SegmentPage, SegmentListError> {
        let camera = camera.clone();
        let cursor = cursor.cloned();
        let result = self
            .read(move |index| index.list(&camera, from, to, limit, cursor.as_ref()))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => SegmentListError::Unavailable,
                RequestError::Failed => SegmentListError::Failed,
            })?;
        result.map_err(|e| match e {
            IndexError::InvalidCursor(_) => SegmentListError::InvalidCursor,
            _ => SegmentListError::Failed,
        })
    }
}

impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read_preauth(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }

    /// The re-validation of an authenticated socket: the authenticated share of the permits (the
    /// 4 reserved included), so an unauthenticated flood cannot fail it (ADR 0007 section 9).
    async fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }
}
