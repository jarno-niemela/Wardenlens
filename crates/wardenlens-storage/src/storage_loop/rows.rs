//! The rows one plan is made from (SEC-2: bounded).

use wardenlens_core::storage::{MAX_OLDEST, SegmentId, SegmentIndex, StoredSegment, Tier};

use super::StorageLoop;
use crate::error::TickError;
use crate::fs::Fs;
use crate::probe::VolumeUsage;

/// Which tiers were cut to their oldest-first prefix by the segment cap.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Truncated {
    pub(super) hot: bool,
    pub(super) archive: bool,
}

impl Truncated {
    pub(super) const fn any(self) -> bool {
        self.hot || self.archive
    }
}

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// Page through both tiers (`oldest` is bounded per call, SEC-2). A tier above the cap
    /// yields its oldest `cap` segments and `true`: the planner consumes oldest first anyway.
    pub(super) fn load_segments(&self) -> Result<(Vec<StoredSegment>, Truncated), TickError> {
        self.load_segments_with(MAX_OLDEST, self.max_segments)
    }

    pub(super) fn load_segments_with(
        &self,
        page: usize,
        cap: usize,
    ) -> Result<(Vec<StoredSegment>, Truncated), TickError> {
        let mut all = Vec::new();
        let mut truncated = Truncated::default();
        for tier in [Tier::Hot, Tier::Archive] {
            let start = all.len();
            let mut after = None;
            loop {
                let rows = self
                    .index
                    .oldest(tier, after, page)
                    .map_err(|_| TickError::Index)?;
                let full = rows.len() == page;
                after = rows.last().map(|s| (s.ended_at, s.id));
                all.extend(rows);
                if all.len().saturating_sub(start) > cap {
                    all.truncate(start.saturating_add(cap));
                    match tier {
                        Tier::Hot => truncated.hot = true,
                        _ => truncated.archive = true,
                    }
                    break;
                }
                if !full {
                    break;
                }
            }
        }
        Ok((all, truncated))
    }

    /// `segments` plus one stand-in archive segment that carries the bytes of the archive rows the
    /// cap cut off (the true archive total from the index, minus the loaded bytes), so the plan's
    /// archive `room` is computed from the true total. The stand-in is newer than every loaded
    /// row, so the planner takes it last, and it is never executed (its id is in no row). Hot
    /// deletes are decided from the hot rows only, so a truncated archive no longer deletes hot
    /// video the archive could take, and the archive's floor is restored from the visible oldest
    /// rows tick after tick.
    ///
    /// Chosen over refusing hot deletes while truncated: that would leave the archive below its
    /// floor for good (no eviction would ever be planned from a wrong `room`).
    pub(super) fn with_unseen_archive(
        &self,
        segments: &[StoredSegment],
    ) -> Result<(Vec<StoredSegment>, Option<SegmentId>), TickError> {
        let totals = self.index.totals().map_err(|_| TickError::Index)?;
        let mut visible = 0_u64;
        let mut newest = None;
        let mut max_id = 0_u64;
        for s in segments {
            max_id = max_id.max(s.id.as_u64());
            if s.tier == Tier::Archive {
                visible = visible.saturating_add(s.bytes);
                newest = newest.max(Some(s.ended_at));
            }
        }
        let mut all = segments.to_vec();
        let mut standin = None;
        let unseen = totals.archive.bytes.saturating_sub(visible);
        if let (true, Some(ended_at), Some(id)) = (unseen > 0, newest, max_id.checked_add(1)) {
            standin = Some(SegmentId::new(id));
            all.push(StoredSegment {
                id: SegmentId::new(id),
                tier: Tier::Archive,
                bytes: unseen,
                ended_at,
            });
        }
        Ok((all, standin))
    }
}
