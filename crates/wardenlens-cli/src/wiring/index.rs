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
//! **Two kinds of caller, two kinds of lock (#410).** The background tasks (the recorders, the
//! storage tick, the downloads' segment open through `StorageFiles`, which has its own cap) call
//! [`SegmentIndex`], which waits on the bare lock ([`SharedIndex::lock_background`]). **Every
//! request-path index closure** goes through the one helper [`SharedIndex::read`]: one of
//! ADR 0007 section 9's 16 lookup permits, taken with `acquire` inside the request's own 2 s
//! deadline, moved into the closure and released inside it; then the timed lock (ADR 0009 section
//! 5.2) against the absolute deadline; then the work. A request that closes at once therefore
//! leaves at most 16 closures, never one per request (ADR 0009 section 7 rule 4). A test greps
//! this directory for a bare lock outside those two places.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Semaphore;

use wardenlens_core::camera::CameraId;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{
    IndexedSegment, SegmentCursor, SegmentId, SegmentIndex, SegmentListError, SegmentLister,
    SegmentPage, StoredSegment, Tier, TierTotals,
};
use wardenlens_core::time::{Timestamp, UnixMs};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_index::{Index, IndexError};

use self::timed::{MonotonicClock, RealClock, Sleeper, ThreadSleeper, lock_until};

mod timed;

#[cfg(test)]
mod tests;

/// ADR 0007 section 9: the lookup permits shared by every request-path index closure.
pub(crate) const LOOKUP_PERMITS: usize = 16;
/// ADR 0009 section 7: the deadline of a read or a lookup (permit wait plus lock wait).
const READ_DEADLINE: Duration = Duration::from_secs(2);

/// A request-path index call that did not produce an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestError {
    /// The deadline passed before a permit or the lock was free: the route answers `503`.
    Unavailable,
    /// The closure panicked or the semaphore closed: the route answers `500`.
    Failed,
}

/// What every request-path closure shares: the permits, the clock and the sleeper.
#[derive(Clone)]
struct Lookups {
    permits: Arc<Semaphore>,
    clock: Arc<dyn MonotonicClock>,
    sleeper: Arc<dyn Sleeper>,
    /// Closures started and not yet returned (the instrumented count of ADR 0007 W1).
    #[cfg(test)]
    outstanding: Arc<tests::Gauge>,
}

/// The index behind a lock, cloneable.
#[derive(Clone)]
pub(crate) struct SharedIndex {
    index: Arc<Mutex<Index>>,
    lookups: Lookups,
}

impl std::fmt::Debug for SharedIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedIndex { .. }")
    }
}

impl SharedIndex {
    pub(crate) fn new(index: Index) -> Self {
        Self::with_timing(index, Arc::new(RealClock::new()), Arc::new(ThreadSleeper))
    }

    fn with_timing(
        index: Index,
        clock: Arc<dyn MonotonicClock>,
        sleeper: Arc<dyn Sleeper>,
    ) -> Self {
        Self {
            index: Arc::new(Mutex::new(index)),
            lookups: Lookups {
                permits: Arc::new(Semaphore::new(LOOKUP_PERMITS)),
                clock,
                sleeper,
                #[cfg(test)]
                outstanding: Arc::default(),
            },
        }
    }

    /// The bare lock, for the background tasks only (the recorders and the storage tick through
    /// [`SegmentIndex`]; the downloads' segment open has its own cap). Never call it from a
    /// request-path closure: use [`SharedIndex::read`].
    ///
    /// Every call is one statement or transaction: a panic elsewhere cannot leave half a row
    /// behind, so a poisoned lock is still usable (the storage crate holds the same rule).
    fn lock_background(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The one helper of every request-path index closure (SEC-10): a lookup permit inside the
    /// request's own deadline, the timed lock against the same absolute deadline, then `work`.
    /// The permit moves into the blocking closure and is released there, when the closure
    /// returns, never when this future is dropped, so closing a request leaves a closure that
    /// is still counted against the 16.
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(crate) async fn read<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        let lookups = self.lookups.clone();
        // Absolute, taken before the permit wait: a closure that starts late gets no new budget.
        let deadline = lookups.clock.now().saturating_add(READ_DEADLINE);
        let permit =
            tokio::time::timeout(READ_DEADLINE, Arc::clone(&lookups.permits).acquire_owned())
                .await
                .map_err(|_| RequestError::Unavailable)?
                .map_err(|_| RequestError::Failed)?;
        let index = Arc::clone(&self.index);
        tokio::task::spawn_blocking(move || {
            // Declared first, dropped last: the count falls before the permit is released.
            let _permit = permit;
            #[cfg(test)]
            let _count = lookups.outstanding.enter();
            let guard = lock_until(
                &index,
                deadline,
                lookups.clock.as_ref(),
                lookups.sleeper.as_ref(),
            )
            .map_err(|_| RequestError::Unavailable)?;
            Ok(work(&guard))
        })
        .await
        .map_err(|_| RequestError::Failed)?
    }
}

impl SegmentIndex for SharedIndex {
    type Error = IndexError;

    fn insert(&mut self, record: &SegmentRecord, tier: Tier) -> Result<SegmentId, IndexError> {
        self.lock_background().insert(record, tier)
    }

    fn get(&self, id: SegmentId) -> Result<Option<IndexedSegment>, IndexError> {
        self.lock_background().get(id)
    }

    fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> Result<SegmentPage, IndexError> {
        self.lock_background().list(camera, from, to, limit, cursor)
    }

    fn set_tier(&mut self, id: SegmentId, tier: Tier) -> Result<(), IndexError> {
        self.lock_background().set_tier(id, tier)
    }

    fn delete(&mut self, id: SegmentId) -> Result<(), IndexError> {
        self.lock_background().delete(id)
    }

    fn oldest(
        &self,
        tier: Tier,
        after: Option<(Timestamp, SegmentId)>,
        n: usize,
    ) -> Result<Vec<StoredSegment>, IndexError> {
        self.lock_background().oldest(tier, after, n)
    }

    fn newest(&self, tier: Tier) -> Result<Option<StoredSegment>, IndexError> {
        self.lock_background().newest(tier)
    }

    fn bytes_by_tier(&self) -> Result<TierTotals, IndexError> {
        self.lock_background().bytes_by_tier()
    }

    fn latest_started_at(&self, camera: &CameraId) -> Result<Option<UnixMs>, IndexError> {
        self.lock_background().latest_started_at(camera)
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
        self.read(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }
}
