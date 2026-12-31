//! Opening the volumes and building the loop with its file ports.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use wardenlens_core::storage::{SegmentIndex, StorageSnapshot};
use wardenlens_fsutil::RootDir;

use super::row_cap::CapCursors;
use super::share::Share;
use super::{MAX_SEGMENTS, NoObserver, StorageLoop, Writes};
use crate::config::StorageConfig;
use crate::error::StorageError;
use crate::files::{RequestFiles, SegmentLookup, StorageFiles};
use crate::fs::{ArchiveSlot, Fs, RealFs};
use crate::index::SharedIndex;
use crate::probe::{Probe, VolumeUsage};
use crate::status::TierRows;
use crate::stuck::StuckFiles;

/// The loop and the `SegmentFiles` implementation that share one index and one archive handle.
pub type Built<I, F, U> = (StorageLoop<I, F, U>, StorageFiles<I>);

/// Builds the loop and the `SegmentFiles` implementation.
pub struct Storage;

impl Storage {
    /// Open the hot root (refusing to start when it is unusable) and build the loop on the real
    /// file system.
    ///
    /// Not available to a production build (`test-support` only): its [`StorageFiles`] reads rows
    /// through the loop's own bare lock, which the request path must never use (#420). The
    /// service builds with [`open_on`](Self::open_on), which requires a lookup.
    ///
    /// # Errors
    /// [`StorageError::HotRoot`], [`StorageError::NoActions`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn open<I, U>(
        cfg: StorageConfig,
        index: I,
        usage: U,
    ) -> Result<Built<I, RealFs, U>, StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
    {
        Self::open_with(cfg, index, usage, |fs| fs)
    }

    /// As [`open`](Self::open), with `wrap` applied to the real file system (tests wrap it in a
    /// fault injector).
    ///
    /// # Errors
    /// As [`open`](Self::open).
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_with<I, U, F>(
        cfg: StorageConfig,
        index: I,
        usage: U,
        wrap: impl FnOnce(RealFs) -> F,
    ) -> Result<Built<I, F, U>, StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
        F: Fs,
    {
        let hot = RootDir::open(&cfg.hot_root).map_err(StorageError::HotRoot)?;
        let index = SharedIndex::new(index);
        let (looper, hot, slot) = Self::build(hot, cfg, index.clone(), usage, wrap)?;
        let files = StorageFiles::new(index, hot, slot);
        Ok((looper, files))
    }

    /// Builds the loop on a hot root that the caller has already opened, so that the
    /// caller (the service) opens the hot root once and shares it with its recorders.
    /// `cfg.hot_root` is then not read.
    ///
    /// # Errors
    /// [`StorageError::NoActions`].
    pub fn open_on<I, U>(
        hot: RootDir,
        cfg: StorageConfig,
        index: I,
        usage: U,
        lookup: Arc<dyn SegmentLookup>,
    ) -> Result<(StorageLoop<I, RealFs, U>, RequestFiles), StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
    {
        let (looper, hot, slot) = Self::build(hot, cfg, SharedIndex::new(index), usage, |fs| fs)?;
        Ok((looper, RequestFiles::new(lookup, hot, slot)))
    }

    /// The loop and the two handles that the file ports share, with `wrap` applied to the real
    /// file system.
    #[expect(
        clippy::type_complexity,
        reason = "private: the loop and the two shared handles, split by the two public callers"
    )]
    fn build<I, U, F>(
        hot: RootDir,
        cfg: StorageConfig,
        index: SharedIndex<I>,
        usage: U,
        wrap: impl FnOnce(RealFs) -> F,
    ) -> Result<(StorageLoop<I, F, U>, Arc<RootDir>, Arc<ArchiveSlot>), StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
        F: Fs,
    {
        if cfg.max_actions_per_tick == 0 {
            return Err(StorageError::NoActions);
        }
        let hot = Arc::new(hot);
        let slot = Arc::new(ArchiveSlot::default());
        let shared_hot = Arc::clone(&hot);
        let shared_slot = Arc::clone(&slot);
        let probe = Probe::new(
            Arc::clone(&hot),
            &cfg.archive_root,
            Arc::clone(&slot),
            allow_same(&cfg),
        );
        let quarantine_count = Arc::new(AtomicU64::new(0));
        let fs = wrap(RealFs::new(hot, slot, Arc::clone(&quarantine_count)));
        let looper = StorageLoop {
            cfg,
            index,
            fs,
            usage,
            probe,
            failures: 0,
            rolling_budget: None,
            rolling_ceiling: None,
            hot_after_last_tick: None,
            index_error_ticks: 0,
            archive_was_available: None,
            returned_pending: false,
            returned_unfinished: 0,
            returned_wait: 0,
            max_segments: MAX_SEGMENTS,
            max_rows: MAX_SEGMENTS,
            cap_after: CapCursors::default(),
            cap_cycle_ticks: 0,
            cap_cycle_failures: 0,
            stuck: StuckFiles::default(),
            room_made: 0,
            writes: Writes::Work,
            unreadable_deleted: None,
            evicted: super::Evictions::default(),
            share: Share::default(),
            hot_quarantine: None,
            observer: Box::new(NoObserver),
            snapshot: StorageSnapshot::initial(),
            quarantine_count,
            rows: (TierRows::default(), TierRows::default()),
        };
        Ok((looper, shared_hot, shared_slot))
    }
}

#[cfg(feature = "test-support")]
const fn allow_same(cfg: &StorageConfig) -> bool {
    cfg.allow_same_filesystem
}

#[cfg(not(feature = "test-support"))]
const fn allow_same(_cfg: &StorageConfig) -> bool {
    false
}
