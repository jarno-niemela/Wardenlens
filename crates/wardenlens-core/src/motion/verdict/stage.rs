//! Plays frames and events to a judge as the analyser and the engine would.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, LightStep, Report, StepCause, ValidFrame};
use super::super::areas::{AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::MotionMask;
use super::super::mask::scenes::{Clip, QUIET, area, cloth, mask_of};
use super::super::picture::Mode;
use super::super::track::Tracker;
use super::{Finding, Judgement, MotionJudge, RaisedBy, Sensitivity};
use crate::events::{EventId, EventSource, EventSources, FilterReason, OpenTimes, Verdict};
use crate::time::MonoMs;

pub(super) const FRAME_MS: u64 = 200;
pub(super) const NONE: Verdict = Verdict::None;
pub(super) const REAL: Verdict = Verdict::Real;
pub(super) const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

pub(super) fn id(event: u64) -> EventId {
    EventId::new(event).unwrap()
}

/// An event that only the camera reports. The sensitivity must not matter.
pub(super) const CAMERA: RaisedBy =
    RaisedBy::of(EventSources::of(EventSource::Cgi), Sensitivity::High);
/// One of the camera and the analysis.
pub(super) const BOTH: RaisedBy = RaisedBy::of(
    EventSources::of(EventSource::Onvif).with(EventSource::Analysis),
    Sensitivity::High,
);

/// One that only the analysis raised.
pub(super) const fn analysis(sensitivity: Sensitivity) -> RaisedBy {
    RaisedBy::of(EventSources::of(EventSource::Analysis), sensitivity)
}

/// An event that did not have to wait.
pub(super) fn at_once(at: MonoMs) -> OpenTimes {
    OpenTimes {
        started: at,
        opened: at,
    }
}

/// One frame of a scene.
#[derive(Debug, Clone, Copy)]
pub(super) enum Shot {
    Cells(CellSet),
    Settling(CellSet),
    LightStep,
    FurtherStep,
    WarmUp,
}

#[derive(Clone)]
pub(super) struct Stage {
    pub(super) judge: MotionJudge,
    pub(super) mask: MotionMask,
    tracker: Tracker,
    pub(super) mode: Mode,
    /// The number of the next report.
    pub(super) number: u64,
    /// When the next frame arrives.
    pub(super) now: u64,
    /// Contrast of the next pictures.
    pub(super) spread: u16,
    pub(super) out: Vec<Judgement>,
}

impl Stage {
    pub(super) fn new(mask: MotionMask) -> Self {
        Self {
            judge: MotionJudge::new(),
            mask,
            tracker: Tracker::new(),
            mode: Mode::Day,
            number: 0,
            spread: 4_000,
            now: 1_000_000,
            out: Vec::new(),
        }
    }

    /// With enough quiet frames for a look-back.
    pub(super) fn ready(mask: MotionMask) -> Self {
        let mut stage = Self::new(mask);
        stage.play(&[QUIET; 40]);
        stage
    }

    /// The user turns the filter on or off, and has no areas.
    pub(super) fn set_filter(&mut self, filter: FilterSwitch) {
        let edit = AreasEdit::new([], filter).unwrap();
        self.mask.edit_areas(&edit);
        self.judge.heed_areas(self.mask.areas());
    }

    /// The camera gets a new analyser, which counts frames and tracks from 0.
    pub(super) fn renew_analyser(&mut self) {
        self.tracker = Tracker::new();
        self.number = 0;
    }

    pub(super) fn show(&mut self, shot: Shot) {
        self.show_with(shot, None);
    }

    /// A frame of which the raising method, another one, says `detector`.
    pub(super) fn show_with(&mut self, shot: Shot, detector: Option<(&Report<'_>, Sensitivity)>) {
        let activity = match shot {
            Shot::Cells(cells) | Shot::Settling(cells) => {
                self.tracker.observe(self.number, &cells);
                let is_settling = matches!(shot, Shot::Settling(_));
                let (blobs, joined) = (self.tracker.blobs(), self.tracker.joined());
                Activity::Valid(ValidFrame::for_test(cells, is_settling, blobs, joined))
            }
            Shot::LightStep | Shot::FurtherStep => {
                self.tracker.end_all();
                Activity::LightStep(LightStep {
                    cause: StepCause::Brightness,
                    changed: QUIET,
                })
            }
            Shot::WarmUp => {
                self.tracker.end_all();
                Activity::WarmingUp
            }
        };
        let report = Report {
            frame: self.number,
            mode: self.mode,
            is_plain: false,
            spread: self.spread,
            is_step_while_settling: matches!(shot, Shot::FurtherStep),
            is_repeat: false,
            ended: self.tracker.ended(),
            activity,
        };
        let at = MonoMs::from_millis(self.now);
        self.judge
            .observe(&report, detector, at, &self.mask, &mut self.out);
        self.number += 1;
        self.now += FRAME_MS;
    }

    pub(super) fn play(&mut self, frames: &[CellSet]) {
        for cells in frames {
            self.show(Shot::Cells(*cells));
        }
    }

    /// The event opens as the next frame arrives.
    pub(super) fn open(&mut self, event: u64) {
        self.open_at(event, self.now);
    }

    pub(super) fn open_at(&mut self, event: u64, at: u64) {
        self.open_after(event, at, at);
    }

    /// The event waited for a token from `started` to `opened`.
    pub(super) fn open_after(&mut self, event: u64, started: u64, opened: u64) {
        let [started, opened] = [started, opened].map(MonoMs::from_millis);
        let times = OpenTimes { started, opened };
        self.judge.open(id(event), times, CAMERA, &mut self.out);
    }

    pub(super) fn close(&mut self, event: u64) {
        self.close_at(event, self.now);
    }

    pub(super) fn close_at(&mut self, event: u64, at: u64) {
        let at = MonoMs::from_millis(at);
        self.judge.close(id(event), at, &mut self.out);
    }

    pub(super) fn last(&self, event: u64) -> Option<Finding> {
        let mut found = self.out.iter().rev();
        found.find(|j| j.event == id(event)).map(|j| j.finding)
    }

    pub(super) fn verdict(&self, event: u64) -> Verdict {
        self.last(event).map_or(Verdict::Pending, Finding::verdict)
    }
}

/// The verdict at the end on an event that opens with the first of `frames` and
/// closes 5 s after the last one.
pub(super) fn judged(mask: &MotionMask, frames: &[CellSet]) -> Verdict {
    let shots: Vec<_> = frames.iter().map(|cells| Shot::Cells(*cells)).collect();
    judged_shots(mask, &shots)
}

pub(super) fn judged_shots(mask: &MotionMask, shots: &[Shot]) -> Verdict {
    let mut stage = Stage::ready(mask.clone());
    stage.open(1);
    for shot in shots {
        stage.show(*shot);
    }
    stage.play(&[QUIET; 25]);
    stage.close(1);
    stage.play(&[QUIET; 3]);
    assert!(stage.judge.events.is_empty(), "the event is over");
    stage.verdict(1)
}

/// A mask that knows [`plant`]: columns 4 to 9, rows 9 to 13 are its area.
pub(super) fn plant_mask() -> MotionMask {
    mask_of(&area(5.0, 10.0, 4, 3), 9)
}

/// The usual motion: 9 cells that swing.
pub(super) fn plant(frames: usize) -> Clip {
    cloth(5.0, frames)
}

/// The plant moves, and `extra` as well.
pub(super) fn plant_and(frames: usize, extra: impl Fn(usize) -> CellSet) -> Clip {
    let mut frames = plant(frames);
    for (k, cells) in frames.iter_mut().enumerate() {
        cells.add(&extra(k));
    }
    frames
}
