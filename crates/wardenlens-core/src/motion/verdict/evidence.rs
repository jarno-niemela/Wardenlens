//! What the frames show against the mask, one frame at a time (rules R0, R1, R2
//! and R4 of ADR 0017 section 5).

use super::super::activity::{Activity, Report, ValidFrame};
use super::super::grid::CellSet;
use super::super::mask::{CENTRE_PARTS, MotionMask};
use super::super::picture::Mode;
use super::super::rules::{BLIND_SPREAD, CLEAR_SPREAD, Sensitivity, is_further_step, moving_blobs};
use super::super::track::{JoinedTracks, MOST_TRACKS, TrackId};
use super::constants::{
    COMPLETE_FRAMES, DOUBT_CELLS, DOUBT_FRAMES, DOUBT_FRAMES_OF_EVENT, DOUBT_WINDOW, INSIDE_CELLS,
    LARGER_CELLS, LARGER_TIMES, OUTSIDE_CELLS, TRACK_FRAMES,
};
use super::finding::{Finding, Findings};
use super::latest::Latest;
use super::way::{Way, counts_until};
use super::{MaskUse, RaisedBy};

/// Where the frames of an event begin.
#[derive(Debug, Clone, Copy)]
pub(super) struct Frames {
    /// With the look-back.
    pub(super) first: u64,
    /// Without it.
    pub(super) own: u64,
}

/// The cells of a track in one frame, as sums.
#[derive(Debug, Clone, Copy, Default)]
struct Current {
    frame: u64,
    outside: u32,
    inside: u32,
    columns: u32,
    rows: u32,
}

/// What a track showed, by frame.
#[derive(Debug, Clone, Copy)]
struct TrackEvidence {
    id: TrackId,
    /// The frame whose blobs are being added.
    current: Current,
    way: Way,
    /// Frames with any cell outside.
    seen_outside: Latest<4>,
    /// Frames that count for R1.
    outside: Latest<TRACK_FRAMES>,
    /// Frames that count for R2.
    larger: Latest<TRACK_FRAMES>,
    /// Frames that count for R4.
    inside: Latest<TRACK_FRAMES>,
    /// The same if one cell is enough.
    any_inside: Latest<TRACK_FRAMES>,
}

impl TrackEvidence {
    const fn new(id: TrackId) -> Self {
        Self {
            id,
            current: Current {
                frame: 0,
                outside: 0,
                inside: 0,
                columns: 0,
                rows: 0,
            },
            way: Way::NONE,
            seen_outside: Latest::NONE,
            outside: Latest::NONE,
            larger: Latest::NONE,
            inside: Latest::NONE,
            any_inside: Latest::NONE,
        }
    }

    /// Adds one of its blobs in frame `frame`.
    fn add_blob(&mut self, frame: u64, blob: &CellSet, area: &CellSet, is_larger: bool) {
        if self.current.frame != frame {
            self.current = Current {
                frame,
                ..Current::default()
            };
        }
        let current = &mut self.current;
        let inside = blob.count_in(area);
        current.inside = current.inside.saturating_add(inside);
        let outside = blob.len().saturating_sub(inside);
        current.outside = current.outside.saturating_add(outside);
        for cell in blob.iter() {
            current.columns = current.columns.saturating_add(cell.column().into());
            current.rows = current.rows.saturating_add(cell.row().into());
        }
        if is_larger {
            self.larger.add(frame);
        }
    }

    /// Counts the frame, once all its blobs are added.
    fn finish_frame(&mut self) {
        let current = self.current;
        if current.outside > 0 {
            self.seen_outside.add(current.frame);
        }
        if current.outside >= OUTSIDE_CELLS {
            self.outside.add(current.frame);
        }
        if current.inside >= INSIDE_CELLS {
            self.inside.add(current.frame);
        }
        if current.inside > 0 {
            self.any_inside.add(current.frame);
        }
        let cells = current.inside.saturating_add(current.outside);
        let centres = [current.columns, current.rows].map(|sum| {
            let parts = sum.saturating_mul(u32::from(CENTRE_PARTS));
            parts.checked_div(cells).unwrap_or(0)
        });
        self.way.add(current.frame, centres);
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
    /// The last frame with a cell outside the mask or a blob much larger than usual, however few
    /// these were, or that was blind. The first two only of frames that are no doubt as a whole.
    unusual: Option<u64>,
    /// The last picture was so plain that nothing could be seen in it (ADR 0019 section 3).
    is_blind: bool,
    /// The last frame is a warm-up, and no report is missing before it.
    is_only_warming_up: bool,
    /// [`Finding::UsualMotion`] if one cell is enough. Not one of the findings,
    /// because it does not hold for every event.
    any_usual: Option<u64>,
    /// Frames in which something moved where nobody watches, of any track: a fast car can be
    /// another one in every frame.
    not_watched: Latest<TRACK_FRAMES>,
    /// The same if one cell is enough.
    any_not_watched: Latest<TRACK_FRAMES>,
    /// The newest frame at which the user did not want filtering.
    filter_off: Option<u64>,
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
            unusual: None,
            is_blind: false,
            is_only_warming_up: false,
            any_usual: None,
            not_watched: Latest::NONE,
            any_not_watched: Latest::NONE,
            filter_off: None,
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

    /// The user does not want filtering at the last frame.
    pub(super) fn see_filter_off(&mut self) {
        self.filter_off = Some(self.frame);
    }

    /// Whether an event whose frames begin with `first` has seen that.
    pub(super) fn is_filter_off_since(&self, first: u64) -> bool {
        self.filter_off >= Some(first)
    }

    /// The mask is in doubt at the last frame.
    pub(super) fn doubt_mask(&mut self) {
        self.found(Finding::MaskNotKnown);
    }

    /// Whether the camera is just coming back: the last frame is a warm-up, and none is missing.
    pub(super) const fn is_only_warming_up(&self) -> bool {
        self.is_only_warming_up
    }

    /// Whether the last [`COMPLETE_FRAMES`] frames all came with or after `first`, and none of
    /// them shows anything unusual. Doubt of any other kind is among the findings.
    pub(super) fn is_complete_since(&self, first: u64) -> bool {
        let clean = self.unusual.map_or(0, |frame| frame.saturating_add(1));
        let next = self.frame.saturating_add(1);
        next.saturating_sub(first.max(clean)) >= COMPLETE_FRAMES
    }

    /// What decides an event of these sources. What is missing before `resumed` is no doubt.
    pub(super) fn since(
        &self,
        frames: Frames,
        resumed: u64,
        raised_by: RaisedBy,
    ) -> Option<Finding> {
        let Frames { first, own } = frames;
        // What may be hidden comes after everything else that can be found.
        let found = self.findings.since(first, resumed, raised_by.is_ours());
        if found.is_some() {
            return found;
        }
        let is_one_enough = raised_by.inside_cells() < INSIDE_CELLS;
        if is_one_enough && self.any_usual >= Some(first) {
            return Some(Finding::UsualMotion);
        }
        let not_watched = if is_one_enough {
            &self.any_not_watched
        } else {
            &self.not_watched
        };
        // What passed before the event says nothing about it.
        (not_watched.oldest() >= Some(own)).then_some(Finding::NotWatched)
    }

    /// Other cells are watched from the frame on that [`observe`](Self::observe) gets next, so no
    /// track goes on.
    pub(super) fn end_tracks(&mut self) {
        self.tracks.clear();
    }

    /// Other cells are watched since the last frame.
    pub(super) fn doubt_areas(&mut self) {
        self.found(Finding::AreasChanged);
    }

    /// In the last frame something came from cells that are not watched into the mask. If they were
    /// watched its way would be known, so this counts as long as a way does.
    pub(super) fn doubt_crossing(&mut self, finding: Finding) {
        self.findings.add(finding, Some(counts_until(self.frame)));
    }

    /// In the last frame so many cells moved that are not watched.
    pub(super) fn see_not_watched(&mut self, cells: u32) {
        if cells > 0 {
            self.any_not_watched.add(self.frame);
        }
        if cells >= INSIDE_CELLS {
            self.not_watched.add(self.frame);
        }
    }

    /// Looks at what the raising method says about the frame that
    /// [`observe`](Self::observe) got last.
    pub(super) fn observe_detector(
        &mut self,
        report: &Report<'_>,
        sensitivity: Sensitivity,
        mask: &MotionMask,
    ) {
        if is_further_step(report) {
            self.found(Finding::LightSeries);
        }
        let Activity::Valid(frame) = report.activity else {
            return;
        };
        let area = mask.area(report.mode);
        let is_outside = |blob: CellSet| blob.count_in(&area) < blob.len();
        if frame.is_wide_change() || moving_blobs(&frame, sensitivity).any(is_outside) {
            self.found(Finding::OnlyDetector);
        }
    }

    pub(super) fn observe(&mut self, report: &Report<'_>, mask: &MotionMask) {
        self.frame = self.frame.saturating_add(1);
        let expected = self.last_report.and_then(|last| last.checked_add(1));
        let is_next = expected == Some(report.frame);
        self.is_only_warming_up = is_next && matches!(report.activity, Activity::WarmingUp);
        if !is_next {
            // A report was left out, or the ids belong to a new analyser.
            self.tracks.clear();
            self.found(Finding::MissingFrames);
        }
        self.last_report = Some(report.frame);
        if MaskUse::of(mask, report.mode) == MaskUse::TooLarge {
            self.found(Finding::MaskTooLarge);
        }

        let sees_from = if self.is_blind {
            CLEAR_SPREAD
        } else {
            BLIND_SPREAD
        };
        self.is_blind = report.spread < sees_from;
        if self.is_blind {
            self.unusual = Some(self.frame);
        }

        if is_further_step(report) {
            self.found(Finding::LightSeries);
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
            let is_larger = is_much_larger(blob.cells(), mask, mode);
            let number = self.frame;
            if is_larger {
                self.unusual = Some(number);
            }
            if let Some(track) = self.track(blob.track()) {
                track.add_blob(number, blob.cells(), &area, is_larger);
            }
        }

        let (findings, frame) = (&mut self.findings, self.frame);
        let mut is_outside = false;
        let seen = self.tracks.iter_mut();
        for track in seen.filter(|track| track.current.frame == frame) {
            track.finish_frame();
            is_outside |= track.current.outside > 0;
            findings.add(Finding::MovedOutside, track.outside.oldest());
            findings.add(Finding::MuchLarger, track.larger.oldest());
            findings.add(Finding::UsualMotion, track.inside.oldest());
            self.any_usual = self.any_usual.max(track.any_inside.oldest());
            if track.current.outside >= DOUBT_CELLS {
                findings.add(Finding::SeenOutside, Some(frame));
            }
            if track.way.is_long() {
                findings.add(Finding::Travelled, Some(frame));
            }
        }
        if is_outside {
            self.see_outside();
        }
    }

    /// The current frame has a cell outside the mask.
    fn see_outside(&mut self) {
        self.unusual = Some(self.frame);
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
        into.way.join(from.way);
        into.seen_outside.add_all(&from.seen_outside);
        into.outside.add_all(&from.outside);
        into.larger.add_all(&from.larger);
        into.inside.add_all(&from.inside);
        into.any_inside.add_all(&from.any_inside);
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
