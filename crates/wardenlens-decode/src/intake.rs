//! What became of the video: whether some arrived that no frame shows (ADR 0019 section 4).
//!
//! Frames alone do not say that a camera went silent. A decoder that finds nothing it can decode, that hangs or that gets no processor time gives
//! none either, and then somebody may walk through video that nobody has seen. So the supervisor also tells what went **into** the decoder.
//!
//! **When it counts as empty.** ffmpeg always holds back the newest 0.3 to 1.8 s ([`delay`](crate::delay)), so it never is empty while it runs. It
//! counts as empty while it holds no more than it did at any of its last 25 frames, and never with more than [`MOST_HELD`].
//!
//! **What went unseen.**
//!
//! * Video arrived for longer than that, and [`SLACK`] more, without a frame.
//! * A frame of the last video before a gap or before the end of the input came out late or damaged ([`timeline`](crate::timeline)).
//! * A session ended by anything but the end of the video, or before its last video came out, or before its last frame was given out.
//! * A new session found video waiting, so some ran while there was no decoder.
//!
//! Whatever cannot be told apart counts as unseen, which only shows an event that could have been filtered.

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use wardenlens_core::live::LiveEndReason;

use crate::end::DecodeEnd;

/// The longest normal delay of the decoder.
pub(crate) const MOST_HELD: Duration = Duration::from_millis(1800);
/// One frame, by which the arrival of the video and of the frames may differ.
const SLACK: Duration = Duration::from_millis(200);
/// A longer wait for the next fragment is silence and not video.
const PAUSE: Duration = Duration::from_secs(1);

/// The video of one camera so far, over all its decoder sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Intake {
    /// When the newest fragment arrived.
    pub newest: Option<Instant>,
    /// The frames that came out of the decoders, the one included that still waits for room in the queue.
    pub frames: u64,
    /// After how many frames video went unseen last.
    pub unseen_after: Option<u64>,
    /// The decoder holds more video than its normal delay.
    pub holds: bool,
}

/// How much a decoder holds, and how much of that is normal.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Held {
    pub(crate) now: Duration,
    pub(crate) normal: Duration,
}

/// Watches one session and keeps the [`Intake`] of the camera up to date.
#[derive(Debug)]
pub(crate) struct Meter {
    intake: watch::Sender<Intake>,
    /// For how long video has arrived since the last frame.
    dry: Duration,
    /// How much video that was by its own time.
    fed: Duration,
    /// The start of the write that is under way, or the end of the last one.
    since: Option<Instant>,
    writing: bool,
    /// The last frame waits for room in the queue.
    is_waiting: bool,
}

impl Meter {
    pub(crate) const fn new(intake: watch::Sender<Intake>) -> Self {
        Self {
            intake,
            dry: Duration::ZERO,
            fed: Duration::ZERO,
            since: None,
            writing: false,
            is_waiting: false,
        }
    }

    /// A fragment of this length arrived and is about to be written.
    pub(crate) fn write_started(&mut self, held: Held, length: Duration, now: Instant) {
        let waited = self.waited(now);
        self.dry = if waited <= PAUSE {
            self.dry.saturating_add(waited)
        } else {
            // Video in bursts: the decoder had time enough for all that came before.
            self.dry.max(self.fed)
        };
        self.fed = self.fed.saturating_add(length);
        (self.since, self.writing) = (Some(now), true);
        self.update(held, |intake| intake.newest = Some(now));
    }

    pub(crate) fn write_done(&mut self, held: Held, now: Instant) {
        self.dry = self.dry.saturating_add(self.waited(now));
        (self.since, self.writing) = (Some(now), false);
        self.update(held, |_| {});
    }

    /// A frame came out. `held` is what was normal before it, and what is held after it. `is_lost`: its own video went unseen.
    pub(crate) fn frame_read(&mut self, held: Held, is_lost: bool, now: Instant) {
        if self.writing {
            self.dry = self.dry.saturating_add(self.waited(now));
            self.since = Some(now);
        }
        let went_unseen = is_lost || self.is_too_long(held);
        (self.dry, self.fed) = (Duration::ZERO, Duration::ZERO);
        self.is_waiting = true;
        let holds = self.holds(held);
        self.intake.send_modify(|intake| {
            if went_unseen {
                intake.unseen_after = Some(intake.frames);
            }
            intake.frames = intake.frames.saturating_add(1);
            intake.holds = holds;
        });
    }

    pub(crate) const fn frame_queued(&mut self) {
        self.is_waiting = false;
    }

    /// The session is over. `is_empty`: its last video came out.
    pub(crate) fn ended(&self, is_empty: bool, cause: Option<&DecodeEnd>) {
        // Whoever counts the frames never gets this one.
        if self.is_waiting {
            self.intake
                .send_modify(|intake| intake.frames = intake.frames.saturating_sub(1));
        }
        let video_ended = matches!(
            cause,
            Some(DecodeEnd::InputEnded(LiveEndReason::SourceLost) | DecodeEnd::SilentVideo)
        );
        if !video_ended || !is_empty || self.is_waiting {
            went_unseen(&self.intake);
        }
        self.intake.send_modify(|intake| intake.holds = false);
    }

    fn waited(&self, now: Instant) -> Duration {
        self.since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }

    fn holds(&self, held: Held) -> bool {
        self.writing || held.now > held.normal
    }

    fn is_too_long(&self, held: Held) -> bool {
        self.dry > held.normal.saturating_add(SLACK)
    }

    fn update(&self, held: Held, change: impl FnOnce(&mut Intake)) {
        let (holds, went_unseen) = (self.holds(held), self.is_too_long(held));
        self.intake.send_modify(|intake| {
            change(intake);
            intake.holds = holds;
            if went_unseen {
                intake.unseen_after = Some(intake.frames);
            }
        });
    }
}

/// Video ran, and no decoder took it.
pub(crate) fn went_unseen(intake: &watch::Sender<Intake>) {
    intake.send_modify(|intake| intake.unseen_after = Some(intake.frames));
}

#[cfg(test)]
mod tests;
