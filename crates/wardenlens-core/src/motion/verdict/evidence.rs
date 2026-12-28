//! What the frames show against the mask, one frame at a time (rules R0, R1, R2
//! and R4 of ADR 0017 section 5).

use super::super::activity::{Activity, Report, ValidFrame};
use super::super::grid::CellSet;
use super::super::mask::MotionMask;
use super::super::picture::Mode;
use super::super::track::{JoinedTracks, MOST_TRACKS, TrackId};
use super::MaskUse;
use super::constants::{
    DOUBT_CELLS, DOUBT_FRAMES, DOUBT_FRAMES_OF_EVENT, DOUBT_WINDOW, INSIDE_CELLS, LARGER_CELLS,
    LARGER_TIMES, OUTSIDE_CELLS, TRACK_FRAMES,
};
use super::finding::{Finding, Findings};
use super::latest::Latest;

/// What a track showed, by frame.
#[derive(Debug, Clone, Copy)]
struct TrackEvidence {
    id: TrackId,
    /// The frame whose blobs are being added, with its cells outside and inside.
    current: (u64, u32, u32),
    /// Frames with any cell outside.
    seen_outside: Latest<4>,
    /// Frames that count for R1.
    outside: Latest<TRACK_FRAMES>,
    /// Frames that count for R2.
    larger: Latest<TRACK_FRAMES>,
    /// Frames that count for R4.
    inside: Latest<TRACK_FRAMES>,
}

impl TrackEvidence {
    const fn new(id: TrackId) -> Self {
        Self {
            id,
            current: (0, 0, 0),
            seen_outside: Latest::NONE,
            outside: Latest::NONE,
            larger: Latest::NONE,
            inside: Latest::NONE,
        }
    }

    /// Adds one of its blobs in frame `frame`. Returns its cells outside in this
    /// frame so far.
    fn add_blob(&mut self, frame: u64, outside: u32, inside: u32, is_larger: bool) -> u32 {
        let (last, before_outside, before_inside) = self.current;
        let (outside, inside) = if last == frame {
            (
                outside.saturating_add(before_outside),
                inside.saturating_add(before_inside),
            )
        } else {
            (outside, inside)
        };
        self.current = (frame, outside, inside);
        if outside > 0 {
            self.seen_outside.add(frame);
        }
        if outside >= OUTSIDE_CELLS {
            self.outside.add(frame);
        }
        if inside >= INSIDE_CELLS {
            self.inside.add(frame);
        }
        if is_larger {
            self.larger.add(frame);
        }
        outside
    }
}

/// Collects the findings from the reports. Its memory is fixed: the analyser has
/// at most [`MOST_TRACKS`] tracks at a time, and only these are kept.
#[derive(Debug, Clone)]
pub(super) struct Evidence {
    /// Frames so far, which is also the number of the last one. Counted here,
    /// because a new analyser counts from 0 again.
    frame: u64,
    /// The number of the last report.
    last_report: Option<u64>,
    /// The tracks that go on, by rising id.
    tracks: Vec<TrackEvidence>,
    /// Frames with cells outside, of any track.
    outside: Latest<DOUBT_FRAMES>,
    outside_of_event: Latest<DOUBT_FRAMES_OF_EVENT>,
    findings: Findings,
}

impl Evidence {
    pub(super) fn new() -> Self {
        Self {
            frame: 0,
            last_report: None,
            tracks: Vec::with_capacity(MOST_TRACKS),
            outside: Latest::NONE,
            outside_of_event: Latest::NONE,
            findings: Findings::NONE,
        }
    }

    /// The number of the last frame; the first one is 1.
    pub(super) const fn frame(&self) -> u64 {
        self.frame
    }

    /// The tracks that are kept, and for how many there is room.
    #[cfg(test)]
    pub(super) fn tracks(&self) -> (usize, usize) {
        (self.tracks.len(), self.tracks.capacity())
    }

    /// What decides an event whose frames begin with `first`.
    pub(super) fn since(&self, first: u64) -> Option<Finding> {
        self.findings.since(first)
    }

    pub(super) fn observe(&mut self, report: &Report<'_>, mask: &MotionMask) {
        self.frame = self.frame.saturating_add(1);
        let expected = self.last_report.and_then(|last| last.checked_add(1));
        if expected != Some(report.frame) {
            // A report was left out, or the ids belong to a new analyser.
            self.tracks.clear();
            self.found(Finding::MissingFrames);
        }
        self.last_report = Some(report.frame);
        if MaskUse::of(mask, report.mode) == MaskUse::TooLarge {
            self.found(Finding::MaskTooLarge);
        }

        match report.activity {
            Activity::WarmingUp => self.found(Finding::MissingFrames),
            Activity::LightStep(_) => self.found(Finding::LightChange),
            // Its cells may belong to the light. The doubt lasts as long, so they
            // need not be looked at.
            Activity::Valid(frame) if frame.is_settling() => self.found(Finding::LightChange),
            Activity::Valid(frame) => self.compare(&frame, mask, report.mode),
        }
        for ended in report.ended {
            if let Ok(at) = self.position(ended.id) {
                self.tracks.remove(at);
            }
        }
    }

    /// Adds a finding that needs only the current frame.
    fn found(&mut self, finding: Finding) {
        self.findings.add(finding, Some(self.frame));
    }

    fn compare(&mut self, frame: &ValidFrame<'_>, mask: &MotionMask, mode: Mode) {
        if frame.is_wide_change() {
            self.found(Finding::WideChange);
        }
        for joined in frame.joined() {
            self.join(*joined);
        }
        let area = mask.area(mode);
        for blob in frame.blobs() {
            let inside = blob.cells().count_in(&area);
            let outside = blob.cells().len().saturating_sub(inside);
            let is_larger = is_much_larger(blob.cells(), mask, mode);
            let number = self.frame;
            let Some(track) = self.track(blob.track()) else {
                continue;
            };
            let outside_of_track = track.add_blob(number, outside, inside, is_larger);
            let track = *track;

            let findings = &mut self.findings;
            findings.add(Finding::MovedOutside, track.outside.oldest());
            findings.add(Finding::MuchLarger, track.larger.oldest());
            findings.add(Finding::UsualMotion, track.inside.oldest());
            if outside_of_track >= DOUBT_CELLS {
                self.found(Finding::SeenOutside);
            }
            if outside > 0 {
                self.see_outside();
            }
        }
    }

    /// The current frame has a cell outside the mask.
    fn see_outside(&mut self) {
        self.outside.add(self.frame);
        self.outside_of_event.add(self.frame);
        let first = self.outside.oldest();
        let is_dense = |first: &u64| self.frame.saturating_sub(*first) < DOUBT_WINDOW;
        self.findings
            .add(Finding::SeenOutside, first.filter(is_dense));
        self.findings
            .add(Finding::SeenOutside, self.outside_of_event.oldest());
    }

    /// Makes two tracks one. What they showed is added up frame by frame.
    ///
    /// Only the cells outside of a frame in which both were seen are not added
    /// up. Such a frame is doubt instead, so that nothing is hidden by it. Four
    /// frames are enough to find it: with an earlier one there were cells
    /// outside in 5 frames, which is doubt as well.
    fn join(&mut self, joined: JoinedTracks) {
        let Ok(at) = self.position(joined.from) else {
            return;
        };
        let from = self.tracks.remove(at);
        let Some(into) = self.track(joined.into) else {
            return;
        };
        let seen = from.seen_outside.iter();
        let common = seen.filter(|frame| into.seen_outside.contains(*frame));
        let common = common.max();
        into.seen_outside.add_all(&from.seen_outside);
        into.outside.add_all(&from.outside);
        into.larger.add_all(&from.larger);
        into.inside.add_all(&from.inside);
        self.findings.add(Finding::SeenOutside, common);
    }

    /// The track with this id, a new one if need be. Never `None`.
    fn track(&mut self, id: TrackId) -> Option<&mut TrackEvidence> {
        let at = self.position(id).unwrap_or_else(|at| {
            self.tracks.insert(at, TrackEvidence::new(id));
            at
        });
        self.tracks.get_mut(at)
    }

    fn position(&self, id: TrackId) -> Result<usize, usize> {
        self.tracks.binary_search_by_key(&id, |track| track.id)
    }
}

/// Whether a blob has more cells than what usually moves there explains (R2).
/// One that is wholly outside the area is compared as well: it has more than 6
/// cells then, which R1 counts in the same frames.
fn is_much_larger(blob: &CellSet, mask: &MotionMask, mode: Mode) -> bool {
    let near = blob.grown();
    let sizes = near.iter().filter_map(|cell| mask.usual_size(mode, cell));
    let usual = sizes.fold(0.0, |largest, size| f64::max(largest, size.into()));
    f64::from(blob.len()) > f64::max(LARGER_TIMES * usual, usual + LARGER_CELLS)
}
