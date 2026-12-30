//! The verdict on one recorded event: a learned mask, the files of the camera and the times of the event go in, and what
//! the judge of the service says comes out.
//!
//! Nothing here knows of labels or scores, so whoever wants an event judged again can call [`judge`], the service too
//! (#897). **A mask does not say what it learned from.** Whether it may judge the event is for the caller to know:
//! `replay` asks [`Taught`](super::taught::Taught).

use wardenlens_core::events::{EventId, EventSource, EventSources, OpenTimes};
use wardenlens_core::motion::{
    ANALYSIS_DELAY_MS, Finding, Judgement, MotionJudge, MotionMask, RaisedBy, Report, Sensitivity,
};

use super::RunError;
use super::input::Segment;
use super::measure::mono;
use super::player::{Player, Window};
use super::reader::{Cause, Hole, LONGEST_STEP_MS};
use super::taught::Ranges;

/// Video that must be there before an event (ADR 0017 section 10): the warm-up of 5 s, the look-back of 3 s, and 2 s more.
const BEFORE_MS: i64 = 10_000;
/// Video that is played before an event if there is so much. A background that is 30 s old is what it is in the service.
const LEAD_IN_MS: i64 = 30_000;
/// The decoder holds its last frames back until it gets more video.
const TAIL_MS: i64 = 2000;

/// When an event was, in wall clock milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EventTime {
    pub(crate) start: i64,
    /// When the engine closed it: its hold time after the last movement.
    pub(crate) close: i64,
}

impl EventTime {
    /// The first and the last instant that must be seen to judge it.
    pub(super) fn needs(self) -> (i64, i64) {
        let delay = i64::try_from(ANALYSIS_DELAY_MS).unwrap_or(i64::MAX);
        (
            self.start.saturating_sub(BEFORE_MS),
            self.close.saturating_add(delay),
        )
    }
}

/// Why there is no verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unjudged {
    /// The user ended the run.
    Stopped,
    /// No file of the list has it.
    NoVideo,
    /// It could not be played.
    Lost(Cause),
    /// It was played, but the judge missed frames: damaged ones, or those of a warm-up after a break.
    MissingFrames,
}

impl Unjudged {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::NoVideo => "no_video",
            Self::Lost(cause) => cause.as_str(),
            Self::MissingFrames => "missing_frames",
        }
    }
}

/// Judges one event. `mask` is a learned mask as the index stores it, `files` are those of the camera in the order of time,
/// and `name` is for the log. Only the files around the event are read.
///
/// The event is judged as one that the camera reported and that did not wait for its turn to open.
pub(crate) async fn judge(
    player: &mut Player,
    mask: &[u8],
    name: &str,
    files: &[Segment],
    event: EventTime,
) -> Result<Result<Finding, Unjudged>, RunError> {
    let mask = MotionMask::from_bytes(mask)?;
    let window = Window {
        from: event.start.saturating_sub(LEAD_IN_MS),
        until: event.needs().1.saturating_add(TAIL_MS),
    };
    let mut watch = Watch::new(event);
    let files = around(files, window).to_vec();
    let play = player.play(name, files, Some(window), |shown| {
        watch.observe(shown.report, shown.at, &mask);
    });
    let account = Box::pin(play).await?;
    Ok(if player.is_stopped() {
        Err(Unjudged::Stopped)
    } else {
        watch.finish(&account.holes)
    })
}

/// The files that can have video of the window, and one more: where it begins, a missing one before it ends.
pub(super) fn around(files: &[Segment], window: Window) -> &[Segment] {
    let first = files.partition_point(|file| file.start <= window.from);
    let end = files.partition_point(|file| file.start <= window.until);
    let (first, end) = (first.saturating_sub(1), end.saturating_add(1));
    files.get(first..end.min(files.len())).unwrap_or_default()
}

/// The judge, and the one event it is told of.
pub(super) struct Watch {
    event: EventTime,
    judge: MotionJudge,
    out: Vec<Judgement>,
    seen: Ranges,
    is_open: bool,
    is_closed: bool,
    found: Option<Finding>,
}

impl Watch {
    pub(super) fn new(event: EventTime) -> Self {
        Self {
            event,
            judge: MotionJudge::new(),
            out: Vec::new(),
            seen: Ranges::default(),
            is_open: false,
            is_closed: false,
            found: None,
        }
    }

    /// Takes the next frame. As in the service, the judge hears of the event before it sees the frame that came after.
    pub(super) fn observe(&mut self, report: &Report<'_>, at: i64, mask: &MotionMask) {
        let Ok(id) = EventId::new(1) else {
            return;
        };
        self.seen.add(at);
        let EventTime { start, close } = self.event;
        if !self.is_open && at >= start {
            self.is_open = true;
            let sources = EventSources::of(EventSource::Onvif);
            let raised_by = RaisedBy::of(sources, Sensitivity::default());
            let (started, opened) = (mono(start), mono(start));
            let times = OpenTimes { started, opened };
            self.judge.open(id, times, raised_by, &mut self.out);
        }
        if !self.is_closed && at >= close {
            self.is_closed = true;
            self.judge.close(id, mono(close), &mut self.out);
        }
        self.judge
            .observe(report, None, mono(at), mask, &mut self.out);
        // The last one counts.
        for judged in self.out.drain(..) {
            self.found = Some(judged.finding);
        }
    }

    /// What was found, if all that is needed was seen.
    pub(super) fn finish(self, holes: &[Hole]) -> Result<Finding, Unjudged> {
        let (from, to) = self.event.needs();
        let reached = self.seen.reach(from);
        if reached.is_none_or(|last| last < to) {
            // The video ended here.
            let end = reached.or_else(|| self.seen.last_before(from));
            let end = end.unwrap_or(i64::MIN);
            // The last frame of a video can be so much older than the end of it.
            let near = end.max(from).saturating_add(LONGEST_STEP_MS);
            let mut holes = holes.iter();
            let hole = holes.find(|hole| hole.to >= end && hole.from <= near);
            return Err(hole.map_or(Unjudged::NoVideo, |hole| Unjudged::Lost(hole.why)));
        }
        match self.found {
            Some(Finding::MissingFrames) => Err(Unjudged::MissingFrames),
            found => Ok(found.unwrap_or(Finding::NoEvidence)),
        }
    }
}
