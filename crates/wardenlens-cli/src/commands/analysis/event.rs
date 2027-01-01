//! The verdict on one recorded event: a learned mask, the files of the camera and the times of the event go in, and what
//! the judge of the service says comes out.
//!
//! Nothing here knows of labels or scores, so whoever wants an event judged again can call [`judge`], the service too
//! (#897). **A mask does not say what it learned from.** Whether it may judge the event is for the caller to know:
//! `replay` asks [`Taught`](super::taught::Taught).

use std::sync::atomic::{AtomicBool, Ordering};

use wardenlens_core::events::{EventId, EventSource, EventSources, OpenTimes, Verdict};
use wardenlens_core::motion::{
    ANALYSIS_DELAY_MS, Activity, AreasEdit, Finding, Judgement, MotionJudge, MotionMask, RaisedBy,
    Report, Sensitivity,
};

use super::RunError;
use super::input::Segment;
use super::measure::mono;
use super::player::{Player, Window};
use super::reader::{self, Cause, Hole, LONGEST_FILE_MS, LONGEST_STEP_MS};
use super::taught::Ranges;

/// Video that must be there before an event (ADR 0017 section 10): the warm-up of 5 s, the look-back of 3 s, and 2 s more.
const BEFORE_MS: i64 = 10_000;
/// Video that is played before an event if there is so much. A background that is 30 s old is what it is in the service.
const LEAD_IN_MS: i64 = 30_000;
/// The decoder holds its last frames back until it gets more video.
const TAIL_MS: i64 = 2000;

/// When an event was, in wall clock milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// What the judge said of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Judged {
    pub(crate) finding: Finding,
    /// How many cells the mask filters in the mode of the event, the fewest if the mode changed. With none, nothing could be filtered as
    /// usual motion.
    pub(crate) cells: u32,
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

/// Judges one event. `mask` is a learned mask as the index stores it, `areas` are what the user has drawn, if he has, `files` are those of the camera in the order of time,
/// and `name` is for the log. Only the files around the event are read. If two of them show the same time, nobody knows which one the
/// event was in, and it is not judged.
///
/// The event is judged as one that the camera reported and that did not wait for its turn to open.
///
/// **What the service does and this does not** (#897 has to see to it):
///
/// - While a camera has areas that cannot be read, the service filters nothing. Whoever calls this must not either.
/// - The mask of the service has learned from the sub stream. A recording is the main stream, which can show another part of the scene and
///   has other noise.
/// - Each frame is analysed on the task that calls this, so it needs a thread of its own, not one that serves requests.
/// - The decoder runs at the priority of a live one. Work that can wait should have a lower one.
///
/// **What nobody can see here:** a clock that was set while a file was recorded. The time of a picture is the start of its file and what
/// was recorded since, but the event has the time of the new clock. So up to the next file, the video of another moment is judged. If the
/// clock went back, the next file often shows some of the same time, but not always that of the event.
pub(crate) async fn judge(
    player: &mut Player,
    mask: &[u8],
    areas: Option<&AreasEdit>,
    name: &str,
    files: &[Segment],
    event: EventTime,
) -> Result<Result<Judged, Unjudged>, RunError> {
    let mut mask = MotionMask::from_bytes(mask)?;
    if let Some(areas) = areas {
        mask.edit_areas(areas);
    }
    let window = Window {
        from: event.start.saturating_sub(LEAD_IN_MS),
        until: event.needs().1.saturating_add(TAIL_MS),
    };
    let candidates = candidates(files, window).to_vec();
    let stop = player.stop();
    let look = move || survey(&candidates, window, event.needs(), &stop);
    let (files, twice) = tokio::task::spawn_blocking(look)
        .await
        .map_err(RunError::Reader)?;
    if player.is_stopped() {
        return Ok(Err(Unjudged::Stopped));
    }
    if twice > LONGEST_STEP_MS {
        return Ok(Err(Unjudged::Lost(Cause::Overlap)));
    }
    let mut watch = Watch::new(event);
    let play = player.play(name, files, Some(window), |shown| {
        watch.observe(shown.report, shown.at, &mask);
    });
    let account = Box::pin(play).await?;
    Ok(if player.is_stopped() {
        Err(Unjudged::Stopped)
    } else {
        let cells = watch.cells.unwrap_or(0);
        let found = watch.finish(&account.holes);
        found.map(|finding| Judged { finding, cells })
    })
}

/// The files that can have video of the window, and one more: where it begins, a missing one before it ends.
pub(super) fn around(files: &[Segment], window: Window) -> &[Segment] {
    let first = files.partition_point(|file| file.start <= window.from);
    let end = files.partition_point(|file| file.start <= window.until);
    let (first, end) = (first.saturating_sub(1), end.saturating_add(1));
    files.get(first..end.min(files.len())).unwrap_or_default()
}

/// The files of [`around`], and all before them that are not too old to reach into the window.
fn candidates(files: &[Segment], window: Window) -> &[Segment] {
    let oldest = window.from.saturating_sub(LONGEST_FILE_MS);
    let old = files.partition_point(|file| file.start <= oldest);
    let first = files.partition_point(|file| file.start <= window.from);
    let end = files.partition_point(|file| file.start <= window.until);
    let files = files.get(..end.saturating_add(1)).unwrap_or(files);
    files
        .get(old.min(first.saturating_sub(1))..)
        .unwrap_or_default()
}

/// The files to play for the window, and the longest stretch of `needs` that more than one file shows, in milliseconds. A clock that went
/// back makes such files, so one can begin long before the window and end in it, although another one began since. It is no sum: at every
/// border the next file can begin a little early. Once `stop` is set no more files are opened.
pub(super) fn survey(
    files: &[Segment],
    window: Window,
    needs: (i64, i64),
    stop: &AtomicBool,
) -> (Vec<Segment>, i64) {
    let near = around(files, window);
    let is_near = |file: &Segment| near.first().is_some_and(|first| file.start >= first.start);
    let (mut played, mut borders) = (Vec::new(), Vec::new());
    let nexts = files.iter().skip(1).map(|next| Some(next.start));
    for (file, next) in files.iter().zip(nexts.chain([None])) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let shown = reader::stretches(file, next);
        if is_near(file) || shown.iter().any(|(_, to)| *to > window.from) {
            played.push(file.clone());
        }
        for (from, to) in shown {
            let (from, to) = (from.max(needs.0), to.min(needs.1));
            if from < to {
                borders.extend([(from, false), (to, true)]);
            }
        }
    }
    // Where one file ends as another begins, the begin comes first, so that the stretch goes on.
    borders.sort_unstable();
    let (mut depth, mut since, mut twice) = (0_u32, 0, 0_i64);
    for (at, is_end) in borders {
        if is_end {
            if depth > 1 {
                twice = twice.max(at.saturating_sub(since));
            }
            depth = depth.saturating_sub(1);
        } else {
            depth = depth.saturating_add(1);
            if depth == 2 {
                since = at;
            }
        }
    }
    (played, twice)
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
    /// A frame of the event came in a warm-up.
    has_missed: bool,
    /// See [`Judged::cells`].
    pub(super) cells: Option<u32>,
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
            has_missed: false,
            cells: None,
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
        if (start..=self.event.needs().1).contains(&at) {
            self.has_missed |= report.activity == Activity::WarmingUp;
            let cells = mask.area(report.mode).len();
            self.cells = Some(self.cells.map_or(cells, |fewest| fewest.min(cells)));
        }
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
            let mut near = holes
                .iter()
                .filter(|hole| hole.to >= end && hole.from <= near);
            // One that ended before the event needs anything took nothing from it. But how long a lost last file was is not known.
            let last = near.clone().next_back().filter(|hole| hole.ms() == 0);
            let hole = near.find(|hole| hole.to > from).or(last);
            return Err(hole.map_or(Unjudged::NoVideo, |hole| Unjudged::Lost(hole.why)));
        }
        let found = self.found.unwrap_or(Finding::NoEvidence);
        // The judge says nothing more of an event that it could not decide in time. What is real stays so, whatever was missed.
        let is_real = found.verdict() == Verdict::Real;
        if found == Finding::MissingFrames || (self.has_missed && !is_real) {
            return Err(Unjudged::MissingFrames);
        }
        Ok(found)
    }
}
