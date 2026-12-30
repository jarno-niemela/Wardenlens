//! Plays frames to the rules as the detector would.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, LightStep, Report, StepCause, ValidFrame};
use super::super::grid::CellSet;
use super::super::picture::Mode;
use super::super::scene::block;
use super::*;
use crate::events::{Engine, EventSource};
use crate::time::UnixMs;

pub(super) const FRAME_MS: u64 = 200;
pub(super) const EPOCH: i64 = 1_700_000_000_000;
pub(super) const HOLD: DurationMs = DurationMs::from_secs(5);

/// The two clocks `ms` after the start of a test.
pub(super) fn at(ms: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(EPOCH + i64::try_from(ms).unwrap()).unwrap(),
        mono: MonoMs::from_millis(ms),
    }
}

/// What a frame shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Shot {
    WarmUp,
    Step,
    FurtherStep,
    Cells(CellSet),
}

/// Something of 4 cells moves.
pub(super) fn moving() -> Shot {
    Shot::Cells(block(10, 10, 4, 1))
}

pub(super) const STILL: Shot = Shot::Cells(CellSet::EMPTY);

#[derive(Debug, Clone, Copy)]
pub(super) struct Picture {
    pub(super) shot: Shot,
    pub(super) spread: u16,
    pub(super) is_repeat: bool,
}

/// A picture with a lot to see.
pub(super) fn clear(shot: Shot) -> Picture {
    with_spread(shot, 4_000)
}

pub(super) fn with_spread(shot: Shot, spread: u16) -> Picture {
    Picture {
        shot,
        spread,
        is_repeat: false,
    }
}

impl Picture {
    pub(super) fn report(&self, frame: u64) -> Report<'static> {
        let step = Activity::LightStep(LightStep {
            cause: StepCause::Brightness,
            changed: CellSet::EMPTY,
        });
        Report {
            frame,
            mode: Mode::Day,
            is_plain: false,
            spread: self.spread,
            is_step_while_settling: self.shot == Shot::FurtherStep,
            is_repeat: self.is_repeat,
            ended: &[],
            activity: match self.shot {
                Shot::WarmUp => Activity::WarmingUp,
                Shot::Step | Shot::FurtherStep => step,
                Shot::Cells(cells) => Activity::Valid(ValidFrame::for_test(cells, false, &[], &[])),
            },
        }
    }
}

/// The open events: always one that only the camera reports, and ours, if it is open.
pub(super) fn snapshot(ours: Option<u64>) -> impl Iterator<Item = (EventId, EventSources)> {
    let theirs = (999, EventSources::of(EventSource::Onvif));
    let ours = ours.map(|id| (id, EventSources::EMPTY.with_analysis()));
    let open = [Some(theirs), ours].into_iter().flatten();
    open.map(|(id, sources)| (EventId::new(id).unwrap(), sources))
}

/// The open events of the engine. `Cgi` stands in for the analysis there.
pub(super) fn open_events(engine: &Engine) -> Vec<(EventId, EventSources)> {
    let as_analysis = |sources: EventSources, source| match source {
        EventSource::Cgi => sources.with_analysis(),
        source => sources.with(source),
    };
    let open = engine.open_events();
    open.map(|event| {
        let sources = event.sources.iter().fold(EventSources::EMPTY, as_analysis);
        (event.id, sources)
    })
    .collect()
}

/// The rules with a clock. Every frame comes 200 ms after the last one.
#[derive(Debug, Clone)]
pub(super) struct Stage {
    pub(super) rules: MotionRules,
    pub(super) now: u64,
    pub(super) number: u64,
    pub(super) out: Vec<MotionSignal>,
}

impl Stage {
    /// With rules that have sent their first `Lost` long ago.
    pub(super) fn new() -> Self {
        let mut stage = Self::fresh();
        stage.rules.is_new = false;
        stage
    }

    /// With new rules.
    pub(super) fn fresh() -> Self {
        Self {
            rules: MotionRules::new(HOLD),
            now: 0,
            number: 0,
            out: Vec::new(),
        }
    }

    pub(super) fn see(&mut self, picture: Picture) {
        self.now += FRAME_MS;
        let report = picture.report(self.number);
        self.number += 1;
        self.rules
            .observe(&report, at(self.now), Sensitivity::Medium, &mut self.out);
    }

    pub(super) fn play(&mut self, picture: Picture, times: usize) {
        for _ in 0..times {
            self.see(picture);
        }
    }

    /// One character per frame: `m` moves, `.` is still, `s` a light step, `f` a
    /// further one, `w` a warm-up, `b` still and blind.
    pub(super) fn show(&mut self, frames: &str) {
        for frame in frames.chars() {
            self.see(match frame {
                'm' => clear(moving()),
                '.' => clear(STILL),
                's' => clear(Shot::Step),
                'f' => clear(Shot::FurtherStep),
                'w' => clear(Shot::WarmUp),
                'b' => with_spread(STILL, 100),
                other => panic!("{other}"),
            });
        }
    }

    pub(super) fn follow(&mut self, open: Option<u64>) {
        self.rules.follow(snapshot(open), &mut self.out);
    }

    /// Time without frames, with a tick at its end.
    pub(super) fn wait(&mut self, ms: u64) {
        self.now += ms;
        self.rules
            .tick(at(self.now), Reports::AllRead, &mut self.out);
    }

    /// The next `missing` reports are lost.
    pub(super) fn miss(&mut self, missing: u64) {
        self.number += missing;
        self.now += missing * FRAME_MS;
    }

    pub(super) fn is_open(&self) -> bool {
        self.rules.open.is_some()
    }

    pub(super) fn take(&mut self) -> Vec<MotionSignal> {
        core::mem::take(&mut self.out)
    }

    /// Starts until the end of the last one has to wait. All signals so far are
    /// forgotten.
    pub(super) fn use_all_starts(&mut self) {
        for _ in 0..10 {
            assert!(!self.rules.is_limited());
            self.show("mmm");
            self.play(clear(STILL), 40); // past the hold
        }
        assert!(self.rules.is_limited());
        self.out.clear();
    }
}
