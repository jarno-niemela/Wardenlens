//! The judge: whether a motion event shows more than what usually moves (ADR 0017
//! section 5, rules R0, R1, R2 and R4).
//!
//! One [`MotionJudge`] per camera follows the reports of its analyser and the
//! events the engine opens. For each event it gives [`Judgement`]s: `Real` when
//! something moved outside the mask or was much larger than usual,
//! `Filtered` when only the usual motion was seen, or only motion where the user does not
//! watch, and `None` in any doubt. Only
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
//! * Cells that the user does not watch are cut out of every frame before any rule sees it
//!   ([`AreaMark::NotWatched`]). The rules then judge what is left as if nothing else had moved.
//!   But what reaches from there into the mask is doubt, and only what moves there during the
//!   event hides it.
//!
//! The judge is pure: the times are inputs, and the same inputs give the same
//! judgements. It needs about 300 KB, allocated when it is made. The history is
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
//! 3. Send each judgement to the engine as [`Judgement::input`], and log its
//!    [`Finding`].
//! 4. When the user has changed the areas or the switch, or they were just read, call
//!    [`heed_areas`](MotionJudge::heed_areas).
//! 5. When video is lost, call [`pass_time`](MotionJudge::pass_time) and
//!    [`lose_video`](MotionJudge::lose_video), but only if no video has arrived that was
//!    not observed. What it gives has to reach the engine before the loss itself does.
//!    The next frame of new video that is no warm-up has to renew the lease at once. If
//!    it turns out before that frame that some video went unseen, call
//!    [`doubt_loss`](MotionJudge::doubt_loss). A warm-up is taken for video after the loss,
//!    so also call that when the last video before it gives one.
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
mod watched;
mod way;

#[cfg(test)]
mod adversary_830_r2_tests;
#[cfg(test)]
mod adversary_830_tests;
#[cfg(test)]
mod adversary_847_tests;
#[cfg(test)]
mod adversary_858_tests;
#[cfg(test)]
mod adversary_917_r2_tests;
#[cfg(test)]
mod adversary_917_r3_tests;
#[cfg(test)]
mod adversary_917_tests;
#[cfg(test)]
mod adversary_942_r2_tests;
#[cfg(test)]
mod adversary_942_r3_tests;
#[cfg(test)]
mod adversary_942_tests;
#[cfg(test)]
mod adversary_r2_tests;
#[cfg(test)]
mod adversary_tests;
#[cfg(test)]
mod analysis_tests;
#[cfg(test)]
mod areas_tests;
#[cfg(test)]
mod complete_tests;
#[cfg(test)]
mod event_tests;
#[cfg(test)]
mod filter_tests;
#[cfg(test)]
mod naive_tests;
#[cfg(test)]
mod not_known_tests;
#[cfg(test)]
mod not_watched_tests;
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
use super::areas::{AreaMark, FilterSwitch, UserAreas};
use super::mask::MotionMask;
use super::picture::Mode;
use super::rules::Sensitivity;
use crate::camera::CameraId;
use crate::events::{
    Arrival, EngineInput, EventId, EventSource, EventSources, FRESH_MS, KEEP_MS, OpenTimes,
    PENDING_MS, Verdict,
};
use crate::time::{DurationMs, MonoMs};
use constants::{
    INSIDE_CELLS, KEPT_ARRIVALS, LARGEST_AREA_CELLS, LOOK_BACK_FRAMES, MOST_EVENTS, MOST_SETTLED,
};
use evidence::{Evidence, Frames};
use watched::Watched;

const DELAY: DurationMs = DurationMs::from_millis(ANALYSIS_DELAY_MS);

/// What the judge can do with the mask of a mode. For the page of the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MaskUse {
    /// The mask is empty and every cell is watched, so nothing is filtered. Mostly because nothing
    /// is learned yet.
    Learning,
    /// Usual motion inside the mask is filtered, and all motion where nobody watches.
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
            0 if mask.areas().cells(AreaMark::NotWatched).is_empty() => Self::Learning,
            0..=LARGEST_AREA_CELLS => Self::Active,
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
        } else if sources.contains(EventSource::Analysis) {
            Origin::Both
        } else {
            Origin::Camera
        })
    }

    /// Whether the analysis is among the sources.
    fn is_ours(self) -> bool {
        self.0 != Origin::Camera
    }

    /// Whether nobody else reports the event.
    const fn is_only_ours(self) -> bool {
        matches!(self.0, Origin::Analysis(_))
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
    /// Video is lost and the evidence up to there is complete, so that a `Filtered` can
    /// stand without the analysis (ADR 0019 section 4). Only
    /// [`lose_video`](MotionJudge::lose_video) says so.
    pub is_complete: bool,
}

impl Judgement {
    /// The verdict: `Real`, `Filtered` or `None`.
    #[must_use]
    pub const fn verdict(self) -> Verdict {
        self.finding.verdict()
    }

    /// What the engine has to hear of it at `at`, for an event of `camera`. The only place
    /// that decides it.
    #[must_use]
    pub fn input(self, camera: CameraId, at: Arrival) -> EngineInput {
        let id = self.event;
        if self.finding == Finding::FilterOff {
            return EngineInput::FilterOff { id, camera, at };
        }
        EngineInput::Judged {
            id,
            camera,
            verdict: self.verdict(),
            complete: self.is_complete,
            at,
        }
    }
}

/// An event that is being judged.
#[derive(Debug, Clone, Copy)]
struct JudgedEvent {
    id: EventId,
    times: OpenTimes,
    raised_by: RaisedBy,
    closed: Option<MonoMs>,
    /// The frames that belong to it, once there are frames up to the open.
    frames: Option<Frames>,
    /// Frames missing before this one are the video that was lost with complete evidence.
    resumed: u64,
    /// The evidence was complete when video was lost, and no frame since then could be
    /// judged.
    is_complete: bool,
    /// The engine was told so, and only frames of the video before the loss came since then.
    is_named: bool,
    verdict: Verdict,
    /// Why it has this verdict; `None` while it is pending.
    finding: Option<Finding>,
    /// The last finding was [`Finding::FilterOff`].
    is_only_filter_off: bool,
}

/// Judges the motion events of one camera.
#[derive(Debug, Clone)]
pub struct MotionJudge {
    watched: Watched,
    evidence: Evidence,
    /// When the last frames arrived, oldest first.
    arrivals: VecDeque<MonoMs>,
    events: Vec<JudgedEvent>,
    /// Filtered events that were judged to their end with complete evidence, why, and when they
    /// closed, oldest first. While the engine keeps them it would show them when video is
    /// lost, unless it is told.
    settled: VecDeque<(EventId, Finding, MonoMs)>,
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
            watched: Watched::new(),
            evidence: Evidence::new(),
            arrivals: VecDeque::with_capacity(KEPT_ARRIVALS),
            events: Vec::with_capacity(MOST_EVENTS),
            settled: VecDeque::with_capacity(MOST_SETTLED),
        }
    }

    /// The user has changed these areas, which [`observe`](Self::observe) gets with the
    /// next frame. If the filter is off, that holds from now on also for an event that
    /// opens before that frame.
    ///
    /// While it is off no judgement is `Filtered`, and an event that was is shown with the
    /// next frame. An event that has seen it off stays shown when it is on again.
    pub fn heed_areas(&mut self, areas: &UserAreas) {
        if areas.filter() == FilterSwitch::Off {
            self.evidence.see_filter_off();
        }
    }

    /// Nobody knows any more whether the mask is what the user wants. What was seen with it up
    /// to now filters no event: one that is filtered is shown at once, which is appended to
    /// `out`, and one that opens in the next 3 s is not filtered either. Its judging must not be
    /// over yet.
    ///
    /// Give [`observe`](Self::observe) an empty mask until it is known again. An event keeps the doubt.
    pub fn doubt_mask(&mut self, out: &mut Vec<Judgement>) {
        self.evidence.doubt_mask();
        for event in &mut self.events {
            out.extend(event.recheck(&self.evidence));
        }
    }

    /// Takes the next report, of a frame that arrived at `at`, and appends what
    /// changed to `out`: at most one judgement per event.
    ///
    /// `mask` has the areas of the user, and in them whether anything may be filtered at all.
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
        let has_changed = self.watched.set(mask.areas().cells(AreaMark::NotWatched));
        if has_changed {
            self.evidence.end_tracks();
        }
        self.evidence.observe(&self.watched.cut(report), mask);
        if has_changed {
            self.evidence.doubt_areas();
        }
        let number = self.evidence.frame();
        let area = || mask.area(report.mode);
        if self.watched.is_crossed(number, report, area) {
            self.evidence.doubt_crossing(Finding::SeenOutside);
        }
        self.evidence.see_not_watched(self.watched.moved(report));
        self.heed_areas(mask.areas());
        if let Some((seen, sensitivity)) = detector {
            let both = (seen, sensitivity);
            if self
                .watched
                .is_crossed_for_detector(number, report, both, area)
            {
                self.evidence.doubt_crossing(Finding::OnlyDetector);
            }
            let cut = self.watched.cut_detector(seen);
            self.evidence.observe_detector(&cut, sensitivity, mask);
        }
        if self.arrivals.len() >= KEPT_ARRIVALS {
            self.arrivals.pop_front();
        }
        self.arrivals.push_back(at);
        self.pass_time(at);
        for event in &mut self.events {
            event.come_back(&self.evidence);
            out.extend(event.judge(&self.evidence, &self.arrivals));
        }
        for event in self.events.extract_if(.., |event| event.is_over(at)) {
            let is_complete = event.is_complete || event.has_complete(&self.evidence);
            let ended = event.finding.zip(event.closed);
            if let Some((finding, closed)) = ended.filter(|_| is_complete) {
                if self.settled.len() >= MOST_SETTLED {
                    self.settled.pop_front();
                }
                self.settled.push_back((event.id, finding, closed));
            }
        }
    }

    /// It is `now`, though no frame says so: what the engine no longer keeps is forgotten.
    pub fn pass_time(&mut self, now: MonoMs) {
        let kept = DurationMs::from_millis(KEEP_MS);
        self.settled
            .retain(|(.., closed)| now < closed.saturating_add(kept));
    }

    /// Video is lost: no frame comes after the last one that was observed. Appends to `out`
    /// again what is filtered with complete evidence, so that the engine keeps it
    /// (ADR 0019 section 4). That can only be an event whose one source is the analysis:
    /// nobody else reports that something goes on. Its last 25 frames, the look-back
    /// included, must all be there, with no cell outside the mask, nothing much larger
    /// than usual and none of the doubts.
    ///
    /// Do not call it while a frame that has arrived waits to be observed: what that one
    /// shows would be left out. Frames of the video before the loss may still come after it.
    /// Then call [`judge_last_frames`](Self::judge_last_frames) and this again.
    pub fn lose_video(&mut self, out: &mut Vec<Judgement>) {
        for event in &mut self.events {
            let is_complete = event.is_complete || event.has_complete(&self.evidence);
            event.is_complete = is_complete && !event.is_filter_off(&self.evidence);
        }
        let open = self.events.iter_mut().filter(|event| event.is_complete);
        let open = open.filter_map(|event| {
            event.is_named = true;
            Some((event.id, event.finding?))
        });
        let settled = self.settled.iter();
        let all = settled.map(|(id, finding, _)| (*id, *finding)).chain(open);
        out.extend(all.map(|(event, finding)| Judgement {
            event,
            finding,
            is_complete: true,
        }));
    }

    /// The last frames of the video before the loss came after [`lose_video`](Self::lose_video),
    /// and no more will. What is no longer complete with them is shown.
    pub fn judge_last_frames(&mut self, out: &mut Vec<Judgement>) {
        for event in &mut self.events {
            if event.is_named && !event.has_complete(&self.evidence) {
                out.push(event.found(Finding::NoEvidence));
            }
        }
    }

    /// Some video before or after the loss was not seen. What [`lose_video`](Self::lose_video) named is
    /// in doubt, also if it has closed.
    pub fn doubt_loss(&mut self, out: &mut Vec<Judgement>) {
        out.extend(self.settled.drain(..).map(|(event, ..)| Judgement {
            event,
            finding: Finding::MissingFrames,
            is_complete: false,
        }));
        for event in self.events.iter_mut().filter(|event| event.waits()) {
            out.push(event.found(Finding::MissingFrames));
        }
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
            frames: None,
            resumed: 0,
            is_complete: false,
            is_named: false,
            verdict: Verdict::Pending,
            finding: None,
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

    /// The sources of event `id` have changed. If it is filtered, or only the switch shows it,
    /// it is looked at again with all it showed so far.
    pub fn join(&mut self, id: EventId, raised_by: RaisedBy, out: &mut Vec<Judgement>) {
        for event in self.events.iter_mut().filter(|event| event.id == id) {
            event.raised_by = raised_by;
            if !raised_by.is_only_ours() {
                // The camera says that something went on in the video that was lost.
                (event.is_complete, event.is_named, event.resumed) = (false, false, 0);
            }
            out.extend(event.recheck(&self.evidence));
        }
    }

    /// The engine closed event `id` at `at`. It is judged up to the first frame
    /// that arrived 0.4 s later or after that, because a frame can be so much older
    /// than its arrival. If the newest frame is over 2 s old, that is doubt at once:
    /// the engine would not hide the event either, unless video was lost with complete
    /// evidence.
    pub fn close(&mut self, id: EventId, at: MonoMs, out: &mut Vec<Judgement>) {
        let is_fresh = self.arrivals.back().is_some_and(|newest| {
            at.saturating_duration_since(*newest) <= DurationMs::from_millis(FRESH_MS)
        });
        let Some(place) = self.events.iter().position(|event| event.id == id) else {
            return;
        };
        if is_fresh || self.events.get(place).is_some_and(JudgedEvent::waits) {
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
        (self.verdict, self.finding) = (finding.verdict(), Some(finding));
        // The engine hears the new verdict, and nothing that is shown is complete.
        (self.is_complete, self.is_named) = (false, false);
        self.is_only_filter_off = finding == Finding::FilterOff;
        Judgement {
            event: self.id,
            finding,
            is_complete: false,
        }
    }

    /// Whether video was lost with complete evidence, and nothing new came yet.
    const fn waits(&self) -> bool {
        self.is_complete || self.is_named
    }

    /// Whether the user did not want filtering at a frame of it.
    fn is_filter_off(&self, evidence: &Evidence) -> bool {
        self.frames
            .is_some_and(|frames| evidence.is_filter_off_since(frames.first))
    }

    /// Whether it is filtered, only the analysis raised it, and the last 25 of its frames
    /// show nothing against it. A filtered event has no doubt of its own.
    fn has_complete(&self, evidence: &Evidence) -> bool {
        let is_filtered = self.verdict.filter_reason().is_some();
        let first = self.frames.map(|frames| frames.first.max(self.resumed));
        is_filtered
            && !self.is_filter_off(evidence)
            && self.raised_by.is_only_ours()
            && first.is_some_and(|first| evidence.is_complete_since(first))
    }

    /// The last frame came after video was lost with complete evidence. A warm-up only says
    /// that nobody saw what was in between, which is no news (ADR 0019 section 4). Any other
    /// frame is judged again as always.
    fn come_back(&mut self, evidence: &Evidence) {
        if evidence.is_only_warming_up() {
            self.is_named = false;
        }
        if self.is_complete && evidence.is_only_warming_up() {
            self.resumed = evidence.frame().saturating_add(1);
        } else {
            self.is_complete = false;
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
        let frames = *self
            .frames
            .get_or_insert_with(|| frames_of(started, evidence.frame(), arrivals));

        let deadline = opened.saturating_add(DurationMs::from_millis(PENDING_MS));
        let is_late = newest >= deadline;
        let is_last = self.is_over(newest);
        // What comes too late for an event that still waits is no evidence, wanted or not.
        let is_off = self.is_filter_off(evidence) && !(is_late && self.verdict == Verdict::Pending);
        let found = evidence.since(frames, self.resumed, self.raised_by);
        let finding = match found.map(|finding| finding.heeding(is_off)) {
            // One that is hidden can still get another reason.
            None | Some(Finding::UsualMotion | Finding::NotWatched)
                if is_late && self.verdict.filter_reason().is_none() =>
            {
                Finding::NoEvidence
            }
            None if is_last => Finding::NoEvidence,
            finding => finding?,
        };
        // An event that is hidden needs no new evidence to stay so.
        let is_change = if finding == Finding::NoEvidence {
            self.verdict == Verdict::Pending
        } else {
            self.may_become(finding)
        };
        is_change.then(|| self.found(finding))
    }

    /// Whether `finding` is news. Another doubt takes back that the switch is the only one.
    fn may_become(&self, finding: Finding) -> bool {
        let is_other = self.is_only_filter_off && finding != Finding::FilterOff;
        self.verdict.may_become(finding.verdict()) || is_other
    }

    /// Whether it is still filtered, or would be, now that its sources or the evidence have changed.
    fn recheck(&mut self, evidence: &Evidence) -> Option<Judgement> {
        if self.verdict.filter_reason().is_none() && !self.is_only_filter_off {
            return None;
        }
        let found = evidence.since(self.frames?, self.resumed, self.raised_by);
        let finding = found.unwrap_or(Finding::NoEvidence);
        let finding = finding.heeding(self.is_filter_off(evidence));
        self.may_become(finding).then(|| self.found(finding))
    }
}

/// The frames of an event: the first is 15 before the first that arrived at its start or later,
/// or before the next one if there is none yet. Its own begin 0.4 s before its start, since the
/// times of the camera and of a frame agree no better than that.
fn frames_of(started: MonoMs, newest: u64, arrivals: &VecDeque<MonoMs>) -> Frames {
    let from = |is_since: &dyn Fn(MonoMs) -> bool| {
        let since = arrivals.iter().rev().take_while(|at| is_since(**at));
        let since = u64::try_from(since.count()).unwrap_or(u64::MAX);
        newest.saturating_add(1).saturating_sub(since)
    };
    Frames {
        first: from(&|at| at >= started).saturating_sub(LOOK_BACK_FRAMES),
        own: from(&|at| at.saturating_add(DELAY) >= started),
    }
}
