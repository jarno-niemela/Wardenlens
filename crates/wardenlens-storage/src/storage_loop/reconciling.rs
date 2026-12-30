//! The start-up reconciliation and the "archive returned" pass (ADR 0005 section 9).

use std::sync::atomic::Ordering;

use wardenlens_core::storage::SegmentIndex;

use super::{RETURNED_PASS_TRIES, StorageLoop};
use crate::error::TickError;
use crate::fs::Fs;
use crate::probe::VolumeUsage;
use crate::reconcile::{Mode, ReconcileReport, Reconciled, Reconciler};
use crate::status;

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// The "archive returned" pass of section 9 (see [`crate::reconcile`]): only keys with an
    /// archive file, a `tier = archive` row or a `tier = hot` row whose hot file is missing;
    /// only the archive `.part` rule; never a hot `.part`, never a hot-only key, and for a key
    /// without a row never the hot file.
    pub(super) fn run_returned_pass(&self) -> ReconcileReport {
        Reconciler::new(
            &self.fs,
            &self.index,
            Mode::Returned,
            true,
            self.cfg.walk_max_entries,
            self.cfg.walk_max_dir_rows,
        )
        .run()
        .report
    }

    /// The start-up reconciliation of section 9: probe both volumes, then walk the roots and
    /// apply the per-key decision table. Run it once, after the index is open and before the
    /// recorders and [`tick`](Self::tick) start. With the archive unavailable it concludes nothing
    /// from an absent archive file: every archive row and file stays, and the report says so
    /// (the "archive returned" pass resolves them when the archive comes back; this call seeds the
    /// loop so that the first available probe counts as that return).
    ///
    /// The result holds counts (never a name) and the newest key seen per camera, for the
    /// recorder's seed. An entry cap that was exceeded is reported (`walk_cap_exceeded`), not an
    /// error: the service starts anyway.
    ///
    /// # Errors
    /// [`TickError::HotVolume`] when the hot volume cannot be probed.
    pub fn reconcile_startup(&mut self) -> Result<Reconciled, TickError> {
        let p = self.probe_now(true);
        p.hot.map_err(TickError::HotVolume)?;
        let done = Reconciler::new(
            &self.fs,
            &self.index,
            Mode::Startup,
            p.archive.is_available(),
            self.cfg.walk_max_entries,
            self.cfg.walk_max_dir_rows,
        )
        .run();
        self.add_unverified(done.report.unverified);
        // Its quarantines went through `Fs::quarantine` like every other. The archive condition
        // of this probe seeds the snapshot until the first tick.
        self.snapshot.quarantined_total = self.quarantine_count.load(Ordering::Relaxed);
        self.snapshot.archive_condition = status::archive_condition(&p.archive, false);
        Ok(done)
    }

    /// The "archive returned" pass could not finish [`RETURNED_PASS_TRIES`] times in a row (the
    /// walk cap or the index): it is backed off, the hold on moves stays, and the hot tier is
    /// planned as if the archive were unavailable. A health error until a pass finishes.
    #[must_use]
    pub const fn returned_pass_unfinished(&self) -> bool {
        self.returned_pending && self.returned_unfinished >= RETURNED_PASS_TRIES
    }
}
