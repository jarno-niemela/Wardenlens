//! The judge: whether a motion event shows more than what usually moves (ADR 0017
//! section 5, rules R0, R1, R2 and R4).
//!
//! One [`MotionJudge`] per camera follows the reports of its analyser and the
//! events the engine opens. For each event it gives [`Judgement`]s: `Real` when
//! something moved outside the mask or was much larger than usual,
//! `Filtered` when only the usual motion was seen, and `None` in any doubt. Only
//! `Filtered` hides an event, so every rule here errs towards the other two.
//!
//! * A judgement can change: `Filtered` becomes `Real` or `None` when a later
//!   frame of the event shows a reason, and `None` becomes `Real`. `Real` is
//!   final. [`Verdict::may_become`] decides, as in the engine.
//! * An event is judged from 3 s before its **first activity**, so that somebody is
//!   seen who walked into the mask before the camera noticed. The engine may open
//!   it up to 40 s after that. All these frames must be there.
//! * A warm-up is a missing frame. A frame that the decoder marks as after a gap
//!   or as damaged must restart the analyser
//!   ([`MotionAnalyser::restart`](super::MotionAnalyser::restart)), and then it
//!   is one.
//!
//! The judge is pure: the times are inputs, and the same inputs give the same
//! judgements. It needs about 160 KB, allocated when it is made. The history is
//! not kept but reduced to the newest frame from which on each finding holds, so
//! an event of an hour costs no more than one of a second.
//!
//! # How to use it
//!
//! 1. Give every report to [`observe`](MotionJudge::observe), warm-ups too, with
//!    the arrival time of the frame. Whether [`MotionMask::observe`] sees a
//!    report before or after the judge does not matter.
//! 2. Call [`open`](MotionJudge::open) for each motion event the engine opens
//!    (not for each signal: the engine can open one by itself) with the times that
//!    [`Engine::open_times`](crate::events::Engine::open_times) gives after that
//!    step, and with the sources it has then ([`RaisedBy`]): it can have both from
//!    the start. Call [`join`](MotionJudge::join) when another source comes to it,
//!    and [`close`](MotionJudge::close) when it closes, with the time of the step.
//!    One step can open and close.
//! 3. Send each judgement to the engine as `EngineInput::Judged`, and one with
//!    [`Finding::FilterOff`] as `EngineInput::FilterOff`. Log its [`Finding`].
//! 4. Call [`set_filter`](MotionJudge::set_filter) when the user switches the filtering
//!    of the camera.
//!
//! # Not here
//!
//! Streaks and light changes are doubt until R3 and R5 are built. They add
//! findings behind [`Finding::UsualMotion`], and need the mode, the end of the
//! tracks and a second look after the close.

mod constants;
mod evidence;
mod finding;
mod latest;
mod way;

#[cfg(test)]
mod adversary_830_tests;
#[cfg(test)]
mod adversary_847_tests;
#[cfg(test)]
mod adversary_r2_tests;
#[cfg(test)]
mod adversary_tests;
#[cfg(test)]
mod analysis_tests;
#[cfg(test)]
mod areas_tests;
#[cfg(test)]
mod event_tests;
#[cfg(test)]
mod filter_tests;
#[cfg(test)]
mod naive_tests;
#[cfg(test)]
mod people_tests;
#[cfg(test)]
mod rule_tests;
#[cfg(test)]
mod stage;

pub use constants::ANALYSIS_DELAY_MS;
pub use finding::Finding;

use std::collections::VecDeque;

use super::activity::Report;
use super::areas::FilterSwitch;
use super::mask::MotionMask;
use super::picture::Mode;
use super::rules::Sensitivity;
use crate::events::{EventId, EventSources, FRESH_MS, OpenTimes, PENDING_MS, Verdict};
use crate::time::{DurationMs, MonoMs};
use constants::{INSIDE_CELLS, KEPT_ARRIVALS, LARGEST_AREA_CELLS, LOOK_BACK_FRAMES, MOST_EVENTS};
use evidence::Evidence;

const DELAY: DurationMs = DurationMs::from_millis(ANALYSIS_DELAY_MS);

/// What the judge can do with the mask of a mode. For the page of the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MaskUse {
    /// The mask is empty, so nothing is filtered. Mostly because nothing is learned yet.
    Learning,
    /// Usual motion inside the mask is filtered.
    Active,
    /// The mask covers more than a quarter of the picture, which no cloth or
    /// plant explains. Nothing is filtered, or the camera would be blind.
    TooLarge,
}

impl MaskUse {
    /// How the mask is used in this mode. The judge asks this for every frame, so
    /// it holds for a mask from the storage as well.
    #[must_use]
    pub fn of(mask: &MotionMask, mode: Mode) -> Self {
        match mask.area(mode).len() {
            0 => Self::Learning,
            1..=LARGEST_AREA_CELLS => Self::Active,
            _ => Self::TooLarge,
        }
    }
}

/// Who raised an event, from its sources. The cells an event of the analysis comes
/// from are the ones it is judged by, so it is judged a little differently (ADR 0019
/// section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RaisedBy(Origin);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    /// Only the camera itself.
    Camera,
    /// Only the analysis, at this sensitivity.
    Analysis(Sensitivity),
    /// Both.
    Both,
}

impl RaisedBy {
    /// `sources` are all that the event has now, `sensitivity` that of the analysis,
    /// which matters only if it is one of them.
    #[must_use]
    pub const fn of(sources: EventSources, sensitivity: Sensitivity) -> Self {
        Self(if sources.is_only_analysis() {
            Origin::Analysis(sensitivity)
        } else if sources.has_analysis() {
            Origin::Both
        } else {
            Origin::Camera
        })
    }

    /// Whether the analysis is among the sources.
    fn is_ours(self) -> bool {
        self.0 != Origin::Camera
    }

    /// Cells of a track inside the mask that count for R4. At high sensitivity one
    /// cell raises an event, so one must be enough to filter it.
    fn inside_cells(self) -> u32 {
        match self.0 {
            Origin::Analysis(sensitivity) => sensitivity.cells().min(INSIDE_CELLS),
            Origin::Camera | Origin::Both => INSIDE_CELLS,
        }
    }
}

/// A new verdict on an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "the engine has to hear of it"]
pub struct Judgement {
    /// The event.
    pub event: EventId,
    /// What was found, which decides the verdict.
    pub finding: Finding,
}

impl Judgement {
    /// The verdict: `Real`, `Filtered` or `None`.
    #[must_use]
    pub const fn verdict(self) -> Verdict {
        self.finding.verdict()
    }
}

/// An event that is being judged.
#[derive(Debug, Clone, Copy)]
struct JudgedEvent {
    id: EventId,
    times: OpenTimes,
    raised_by: RaisedBy,
    closed: Option<MonoMs>,
    /// The first frame that belongs to it, once there are frames up to the open.
    first: Option<u64>,
    verdict: Verdict,
    /// The last finding was [`Finding::FilterOff`].
    is_only_filter_off: bool,
}

/// Judges the motion events of one camera.
#[derive(Debug, Clone)]
pub struct MotionJudge {
    evidence: Evidence,
    /// When the last frames arrived, oldest first.
    arrivals: VecDeque<MonoMs>,
    events: Vec<JudgedEvent>,
    filter: FilterSwitch,
}

impl Default for MotionJudge {
    fn default() -> Self {
        Self::new()
    }
}

impl MotionJudge {
    /// A judge that has seen nothing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            evidence: Evidence::new(),
            arrivals: VecDeque::with_capacity(KEPT_ARRIVALS),
            events: Vec::with_capacity(MOST_EVENTS),
            filter: FilterSwitch::On,
        }
    }

    /// Whether the user wants filtering, from now on. While it is off no judgement is
    /// `Filtered`, and an event that was is shown with the next frame. An event that has
    /// seen it off stays shown when it is on again.
    pub fn set_filter(&mut self, filter: FilterSwitch) {
        self.filter = filter;
        self.heed_filter();
    }

    fn heed_filter(&mut self) {
        if self.filter == FilterSwitch::Off {
            self.evidence.see_filter_off();
        }
    }

    /// Takes the next report, of a frame that arrived at `at`, and appends what
    /// changed to `out`: at most one judgement per event.
    ///
    /// `report` is always that of the running average, which the mask learns from. If
    /// another method raises the events, `detector` is its report of the same frame,
    /// and its sensitivity. What only that one sees outside the mask is doubt about
    /// an event of the analysis. `None` says that the average raises them, or nobody.
    pub fn observe(
        &mut self,
        report: &Report<'_>,
        detector: Option<(&Report<'_>, Sensitivity)>,
        at: MonoMs,
        mask: &MotionMask,
        out: &mut Vec<Judgement>,
    ) {
        self.evidence.observe(report, mask);
        self.heed_filter();
        if let Some((report, sensitivity)) = detector {
            self.evidence.observe_detector(report, sensitivity, mask);
        }
        if self.arrivals.len() >= KEPT_ARRIVALS {
            self.arrivals.pop_front();
        }
        self.arrivals.push_back(at);
        for event in &mut self.events {
            out.extend(event.judge(&self.evidence, &self.arrivals));
        }
        self.events.retain(|event| !event.is_over(at));
    }

    /// The engine opened motion event `id`. If the frames up to now decide it, the
    /// judgement is appended to `out` at once.
    ///
    /// A camera has one open event, so one that was still open is closed.
    ///
    /// An event is refused when it started before the frames the judge remembers
    /// (45 s), or when 15 events are being judged already. It gets
    /// [`Finding::MissingFrames`] at once and is always shown, but it never becomes
    /// `Real`, whatever is seen later.
    pub fn open(
        &mut self,
        id: EventId,
        times: OpenTimes,
        raised_by: RaisedBy,
        out: &mut Vec<Judgement>,
    ) {
        let before = self.events.iter().find(|event| event.closed.is_none());
        if let Some(before) = before.map(|event| event.id) {
            self.close(before, times.opened, out);
        }
        let mut event = JudgedEvent {
            id,
            times,
            raised_by,
            closed: None,
            first: None,
            verdict: Verdict::Pending,
            is_only_filter_off: false,
        };
        // Without a frame from before the start it is not known what is missing.
        // So many events at a time can only wait for frames that do not come.
        let first = self.arrivals.front();
        let is_unseen = first.is_some_and(|first| *first >= times.started);
        if is_unseen || self.events.len() >= MOST_EVENTS {
            out.push(event.found(Finding::MissingFrames));
            return;
        }
        out.extend(event.judge(&self.evidence, &self.arrivals));
        self.events.push(event);
    }

    /// The sources of event `id` have changed. If it is filtered, it is looked at again
    /// with all it showed so far.
    pub fn join(&mut self, id: EventId, raised_by: RaisedBy, out: &mut Vec<Judgement>) {
        for event in self.events.iter_mut().filter(|event| event.id == id) {
            event.raised_by = raised_by;
            out.extend(event.recheck(&self.evidence));
        }
    }

    /// The engine closed event `id` at `at`. It is judged up to the first frame
    /// that arrived 0.4 s later or after that, because a frame can be so much older
    /// than its arrival. If the newest frame is over 2 s old, that is doubt at once:
    /// the engine would not hide the event either.
    pub fn close(&mut self, id: EventId, at: MonoMs, out: &mut Vec<Judgement>) {
        let is_fresh = self.arrivals.back().is_some_and(|newest| {
            at.saturating_duration_since(*newest) <= DurationMs::from_millis(FRESH_MS)
        });
        let Some(place) = self.events.iter().position(|event| event.id == id) else {
            return;
        };
        if is_fresh {
            for event in self.events.iter_mut().skip(place).take(1) {
                event.closed = Some(at);
            }
        } else {
            let mut event = self.events.remove(place);
            if event.verdict.may_become(Verdict::None) {
                out.push(event.found(Finding::MissingFrames));
            }
        }
    }
}

impl JudgedEvent {
    fn found(&mut self, finding: Finding) -> Judgement {
        self.verdict = finding.verdict();
        self.is_only_filter_off = finding == Finding::FilterOff;
        Judgement {
            event: self.id,
            finding,
        }
    }

    /// Whether no frame after one that arrived at `at` can show the event.
    fn is_over(&self, at: MonoMs) -> bool {
        self.closed
            .is_some_and(|closed| at >= closed.saturating_add(DELAY))
    }

    /// Judges it with all frames so far. `None` when nothing changes.
    fn judge(&mut self, evidence: &Evidence, arrivals: &VecDeque<MonoMs>) -> Option<Judgement> {
        let newest = *arrivals.back()?;
        let OpenTimes { started, opened } = self.times;
        if newest.saturating_add(DELAY) < opened {
            return None; // what happened at the open is not analysed yet
        }
        let first = *self
            .first
            .get_or_insert_with(|| first_frame(started, evidence.frame(), arrivals));

        let deadline = opened.saturating_add(DurationMs::from_millis(PENDING_MS));
        let is_late = newest >= deadline;
        let is_last = self.is_over(newest);
        // What comes too late for an event that still waits is no evidence, wanted or not.
        let is_off =
            evidence.is_filter_off_since(first) && !(is_late && self.verdict == Verdict::Pending);
        let finding = match evidence.since(first, self.raised_by) {
            Some(finding) if is_off && finding.verdict().filter_reason().is_some() => {
                Finding::FilterOff
            }
            None | Some(Finding::UsualMotion) if is_late => Finding::NoEvidence,
            None if is_last => Finding::NoEvidence,
            finding => finding?,
        };
        // An event that is hidden needs no new evidence to stay so.
        let is_change = if finding == Finding::NoEvidence {
            self.verdict == Verdict::Pending
        } else {
            // Another doubt takes back that the switch is the only one.
            let is_other = self.is_only_filter_off && finding != Finding::FilterOff;
            self.verdict.may_become(finding.verdict()) || is_other
        };
        is_change.then(|| self.found(finding))
    }

    /// Whether it is still filtered now that its sources have changed.
    fn recheck(&mut self, evidence: &Evidence) -> Option<Judgement> {
        self.verdict.filter_reason()?;
        let found = evidence.since(self.first?, self.raised_by);
        let finding = found.unwrap_or(Finding::NoEvidence);
        let is_change = self.verdict.may_become(finding.verdict());
        is_change.then(|| self.found(finding))
    }
}

/// The first frame of an event: 15 frames before the first that arrived at its
/// start or later, or before the next one if there is none yet.
fn first_frame(started: MonoMs, newest: u64, arrivals: &VecDeque<MonoMs>) -> u64 {
    let since = arrivals.iter().rev().take_while(|at| **at >= started);
    let since = u64::try_from(since.count()).unwrap_or(u64::MAX);
    let next = newest.saturating_add(1);
    next.saturating_sub(since).saturating_sub(LOOK_BACK_FRAMES)
}
