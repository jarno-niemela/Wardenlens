//! From active cells to the start and end of a motion event (ADR 0019 section 3).
//!
//! One [`MotionRules`] per camera follows the reports of its detector and says
//! what an event source would say: [`Active`](MotionSignal::Active),
//! [`Inactive`](MotionSignal::Inactive), [`Lost`](MotionSignal::Lost) and
//! [`Connected`](MotionSignal::Connected).
//!
//! * **A start is never dropped and never waits.** Three moving frames of five are
//!   one. When there were too many starts, it is the *end* of an event that waits.
//! * **What was not seen is never told as "nothing moves".** Without video an event
//!   ends as `Lost`, and [`watch`](MotionRules::watch) says that a picture is
//!   blind or frozen.
//! * **Late is not lost.** Frames are judged by their own numbers and arrival
//!   times, whenever their reports are read. Single reports that are missing hide
//!   no start either.
//! * Whatever cannot be told from a person is movement: a light that flashes, a
//!   wide change, a camera that goes from colour to grey and back.
//!
//! The rules are pure: the times are inputs, durations are counted in frames or on
//! the monotonic clock, and the wall clock only stamps. They need less than 1 KB
//! and allocate nothing.

mod bucket;
mod constants;
mod seen;
mod sight;

#[cfg(test)]
mod adversary_847_tests;
#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod stage;
#[cfg(test)]
mod table_tests;

pub use seen::Sensitivity;
pub(super) use seen::{is_further_step, moving_blobs, moving_cells};

use super::activity::Report;
use super::constants::LONGEST_STEP_MS;
use crate::events::{Arrival, EventId, EventSource, EventSources};
use crate::time::{DurationMs, MonoMs};
use bucket::Bucket;
pub(super) use constants::{BLIND_SPREAD, CLEAR_SPREAD};
use constants::{QUIET_FRAMES, SILENCE_MS, START_FRAMES, STILL_FRAMES, WINDOW};
use seen::Seen;
use sight::Sight;

/// What the engine has to hear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "the engine has to hear of it"]
pub enum MotionSignal {
    /// Something moves, since this frame.
    Active(Arrival),
    /// Nothing moves any more. This frame was the last in which something did.
    Inactive(Arrival),
    /// It cannot be told any more whether something moves. This was the last frame
    /// that said so.
    ///
    /// It is also the first signal of new rules, with the time of their first call:
    /// the source may still be active from the rules before them.
    Lost(Arrival),
    /// The first frame after a `Lost` that can show movement. A loss without an open event is not
    /// signalled, only shown by [`MotionRules::watch`].
    Connected(Arrival),
}

/// Whether the camera is watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Watch {
    /// Movement would be seen.
    Watching,
    /// Frames arrive, but the background is not known yet.
    WarmingUp,
    /// Movement could be missed.
    NotWatching(NotWatching),
}

/// Why a camera is not watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NotWatching {
    /// No frame for 2 s, or none yet. Who feeds the rules knows the reason.
    NoFrames,
    /// The pictures show next to nothing, as from a covered lens or at night
    /// without a light (`picture_plain`). Movement that shows all the same still
    /// starts an event.
    PicturePlain,
    /// The same picture for 60 s: the stream is stuck (`picture_frozen`).
    PictureFrozen,
}

/// Whether reports still come of frames that have arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reports {
    /// No frame that has arrived waits anywhere: not in the decoder, the analyser or a
    /// queue.
    AllRead,
    /// Some do, so frames still come although none was read for a while.
    Waiting,
}

/// What the last frame, or its absence, says about the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Video {
    Missing,
    WarmingUp,
    Running,
}

/// The end of an event that is due. It waits while no start is left.
#[derive(Debug, Clone, Copy)]
enum End {
    Calm(Arrival),
    Lost(Arrival),
}

/// An event that is open as far as the rules know.
#[derive(Debug, Clone, Copy)]
struct Open {
    last_moving: Arrival,
    /// The last frame that was quiet or moving.
    last_seen: Arrival,
    end: Option<End>,
}

/// Turns the reports of one camera into the signals of an event source: when a
/// movement starts and when it ends (ADR 0019 section 3).
///
/// # How to use it
///
/// 1. Give every report to [`observe`](Self::observe), warm-ups too, and call
///    [`tick`](Self::tick) at least once a second, also while no frame comes. It
///    wants to know whether frames still wait: late ones are no lost video.
/// 2. Send each signal to the engine in this order. Its [`Arrival`] is that of the
///    frame it speaks of, so an end that waited is up to 127 s old. Both clocks
///    belong to that frame, as the engine demands.
///    The first one is always a `Lost`. So rules can be made anew at any time, and
///    nothing of the old ones stays active or latched in the engine.
/// 3. The engine can close an event by itself, above all at `max_open`. Subscribe to
///    the event feed **before** the first report, and call
///    [`follow`](Self::follow) for each change of a `motion` event of the
///    camera, and after the feed has lagged or ended.
#[derive(Debug, Clone)]
pub struct MotionRules {
    /// How long the engine holds an event after its `Inactive`.
    hold: DurationMs,
    bucket: Bucket,
    sight: Sight,
    video: Video,
    /// The largest time so far.
    now: MonoMs,
    /// The number of the next report.
    next_report: Option<u64>,
    newest_frame: Option<MonoMs>,
    /// When the last report was read, as far as the times tell.
    last_read: Option<MonoMs>,
    /// The last counted frames, newest first: when it arrived, if it was moving.
    window: [Option<Arrival>; WINDOW],
    /// Quiet frames since the last moving one.
    quiet: u32,
    /// Counted frames since the last moving one, blind ones too.
    still: u32,
    open: Option<Open>,
    /// The event of the engine that the last start opened or joined, once known.
    event: Option<EventId>,
    /// Before this time a start joins the event that just ended.
    joins_until: Option<MonoMs>,
    /// A `Lost` was sent and no `Connected` yet.
    is_lost: bool,
    /// Nothing was sent yet.
    is_new: bool,
}

impl MotionRules {
    /// Rules that have seen nothing. `hold` is that of the engine
    /// ([`EnginePolicy::hold`](crate::events::EnginePolicy::hold)).
    #[must_use]
    pub const fn new(hold: DurationMs) -> Self {
        Self {
            hold,
            bucket: Bucket::FULL,
            sight: Sight::NEW,
            video: Video::Missing,
            now: MonoMs::from_millis(0),
            next_report: None,
            newest_frame: None,
            last_read: None,
            window: [None; WINDOW],
            quiet: 0,
            still: 0,
            open: None,
            event: None,
            joins_until: None,
            is_lost: false,
            is_new: true,
        }
    }

    /// Whether the camera is watched, for its page and the log. Lost video comes
    /// before a frozen picture, and that before a plain one.
    #[must_use]
    pub const fn watch(&self) -> Watch {
        match self.video {
            Video::Missing => Watch::NotWatching(NotWatching::NoFrames),
            Video::WarmingUp => Watch::WarmingUp,
            Video::Running if self.sight.is_frozen() => {
                Watch::NotWatching(NotWatching::PictureFrozen)
            }
            Video::Running if self.sight.is_blind() => {
                Watch::NotWatching(NotWatching::PicturePlain)
            }
            Video::Running => Watch::Watching,
        }
    }

    /// Whether an end waits because of the limit per hour (`limited`): the open
    /// event may have ended long ago.
    #[must_use]
    pub const fn is_limited(&self) -> bool {
        matches!(self.open, Some(Open { end: Some(_), .. }))
    }

    /// Takes the next report, of a frame that arrived at `at`, and appends what the
    /// engine has to hear to `out`: at most two signals.
    ///
    /// The sensitivity can change with any frame.
    ///
    /// Reports can be missing by their [number](Report::frame). If the frames around
    /// the hole arrived at most 1 s apart, which is what the analyser bridges too,
    /// the missing ones count as frames that could not be seen: neither moving nor
    /// quiet, and the quiet ones are counted anew. A longer hole is lost video.
    pub fn observe(
        &mut self,
        report: &Report<'_>,
        at: Arrival,
        sensitivity: Sensitivity,
        out: &mut Vec<MotionSignal>,
    ) {
        self.begin(at, out);
        let missing = self.missing_before(report.frame, at.mono);
        let is_next = self.next_report == Some(report.frame);
        self.next_report = report.frame.checked_add(1);
        self.newest_frame = self.newest_frame.max(Some(at.mono));
        self.last_read = Some(self.now);
        match missing {
            Some(0) => {}
            Some(missing) => {
                let missing = u32::try_from(missing).unwrap_or(u32::MAX);
                self.quiet = 0;
                self.still = self.still.saturating_add(missing);
            }
            None => self.lose(),
        }
        self.sight.observe(report, is_next || missing.is_some());

        self.video = Video::Running;
        match Seen::of(report, sensitivity) {
            Seen::Nothing => {
                self.video = Video::WarmingUp;
                self.lose();
            }
            Seen::LightStep => self.window = [None; WINDOW],
            Seen::FurtherStep => self.count(at, true, false, out),
            Seen::Valid { is_moving } => {
                let is_quiet = !is_moving && self.sight.can_be_quiet(report.spread);
                self.count(at, is_moving, is_quiet, out);
            }
        }
        self.send_end(out);
    }

    /// Time has passed: `now` is on the clocks of the frames. Appends at most one
    /// signal to `out`.
    ///
    /// No report for 2 s is lost video, unless frames still wait. The 2 s count from the
    /// last report that was read, however old its frame was: from the last tick
    /// before it, or from its arrival if that was later. So a host that is always
    /// behind by the same time loses nothing.
    ///
    /// If [`Reports::AllRead`] is wrong, an event can end as lost too early. No start is
    /// lost, but movement that goes on starts another event, which can begin before
    /// that end and takes one more start.
    pub fn tick(&mut self, now: Arrival, reports: Reports, out: &mut Vec<MotionSignal>) {
        self.begin(now, out);
        let silence = DurationMs::from_millis(SILENCE_MS);
        if reports == Reports::AllRead
            && let Some(last) = self.last_read
            && self.now.saturating_duration_since(last) >= silence
        {
            self.video = Video::Missing;
            self.end_as_lost();
        }
        self.send_end(out);
    }

    /// Something happened to a `motion` event of the camera. `open` are those that are
    /// open **now** with their sources, from a new snapshot of the open set, not from
    /// the message: a message can be late or come twice. Appends at most one signal
    /// to `out`.
    ///
    /// The event of the rules is the one that has the analysis itself as a source.
    /// One that only the camera reports is not, even if it is the only one. If there
    /// is none, the engine closed it by itself. Then `Inactive`, or the `Lost` that
    /// was waiting, releases the source, and movement that goes on starts a new
    /// event after 3 frames. If the engine has opened another one, that is ours from
    /// now on.
    pub fn follow(
        &mut self,
        open: impl IntoIterator<Item = (EventId, EventSources)>,
        out: &mut Vec<MotionSignal>,
    ) {
        let Some(ours) = self.open else {
            return; // our own end closed it
        };
        let mut open = open.into_iter();
        let Some((id, _)) = open.find(|(_, sources)| sources.contains(EventSource::Analysis))
        else {
            self.window = [None; WINDOW];
            self.close(ours.end.unwrap_or(End::Calm(ours.last_moving)), out);
            self.joins_until = None;
            return;
        };
        if self.event.replace(id).is_some_and(|known| known != id) {
            self.bucket.take(self.now);
            if let Some(end) = ours.end {
                self.close(end, out);
            }
        }
    }

    /// What every call begins with.
    fn begin(&mut self, now: Arrival, out: &mut Vec<MotionSignal>) {
        self.now = self.now.max(now.mono);
        if core::mem::take(&mut self.is_new) {
            self.is_lost = true;
            out.push(MotionSignal::Lost(now));
        }
    }

    /// How many reports are missing between the last one and `number`. `None` if that
    /// is lost video, or if it is another count.
    fn missing_before(&self, number: u64, at: MonoMs) -> Option<u64> {
        let step = at.saturating_duration_since(self.newest_frame?);
        let is_short = step <= DurationMs::from_millis(LONGEST_STEP_MS);
        let missing = number.checked_sub(self.next_report?)?;
        is_short.then_some(missing)
    }

    /// Counts a valid frame or a further light step.
    fn count(&mut self, at: Arrival, moves: bool, is_quiet: bool, out: &mut Vec<MotionSignal>) {
        if core::mem::take(&mut self.is_lost) {
            out.push(MotionSignal::Connected(at));
        }
        self.window.rotate_right(1);
        let [newest, ..] = &mut self.window;
        *newest = moves.then_some(at);
        if moves {
            self.quiet = 0;
            self.still = 0;
        } else {
            self.quiet = self.quiet.saturating_add(is_quiet.into());
            self.still = self.still.saturating_add(1);
        }

        let moving = self.window.iter().flatten();
        // A late frame that is still does not repeat a movement that has ended.
        let is_start = moves && moving.clone().count() >= START_FRAMES;
        let first = moving.last().copied().filter(|_| is_start);
        let Some(open) = &mut self.open else {
            if let Some(first) = first {
                self.start(first, at, out);
            }
            return;
        };
        if moves {
            open.last_moving = at;
        }
        if moves || is_quiet {
            open.last_seen = at;
        }
        // After lost video it takes a start to go on: the camera has just come back.
        if is_start || (moves && matches!(open.end, Some(End::Calm(_)))) {
            open.end = None;
        }
        if open.end.is_none() {
            if self.quiet >= QUIET_FRAMES {
                open.end = Some(End::Calm(open.last_moving));
            } else if self.still >= STILL_FRAMES {
                // Most of the picture cannot be seen.
                open.end = Some(End::Lost(open.last_seen));
            }
        }
    }

    fn start(&mut self, first: Arrival, at: Arrival, out: &mut Vec<MotionSignal>) {
        if self.joins_until.is_none_or(|until| self.now >= until) {
            self.bucket.take(self.now);
            self.event = None;
        }
        self.open = Some(Open {
            last_moving: at,
            last_seen: at,
            end: None,
        });
        out.push(MotionSignal::Active(first));
    }

    /// The video was interrupted, so the frames before say nothing about those after.
    /// The quiet ones need no reset: an end is due now, and the movement that could
    /// take it back resets them.
    fn lose(&mut self) {
        self.window = [None; WINDOW];
        self.end_as_lost();
    }

    fn end_as_lost(&mut self) {
        if let Some(open) = &mut self.open
            && open.end.is_none()
        {
            open.end = Some(End::Lost(open.last_seen));
        }
    }

    /// Sends an end that is due, but only while a start is left, so that the next
    /// start never has to wait. The window stays: a movement may just have begun.
    fn send_end(&mut self, out: &mut Vec<MotionSignal>) {
        if let Some(Open { end: Some(end), .. }) = self.open
            && self.bucket.has_start(self.now)
        {
            self.close(end, out);
        }
    }

    fn close(&mut self, end: End, out: &mut Vec<MotionSignal>) {
        self.open = None;
        match end {
            End::Calm(at) => {
                self.joins_until = Some(self.now.saturating_add(self.hold));
                out.push(MotionSignal::Inactive(at));
            }
            End::Lost(at) => {
                self.joins_until = None; // the engine closes at once, without a hold
                self.is_lost = true;
                out.push(MotionSignal::Lost(at));
            }
        }
    }
}
