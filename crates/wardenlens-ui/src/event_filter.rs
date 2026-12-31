//! The pure half of the page with the false-alarm filter of one camera (task #912, ADR 0017 sections 7 to 9 and 12): what the
//! page says, and what its switch does. `filter_page.rs` fetches and draws.
//!
//! ```text
//!              press                 200
//! no change ----------> on its way ----------> saved
//!                         |  |  '--- refused ------------------> not changed, and why
//!                         |  '------ 409 --> read again -------> asks again, or it is so already
//!                         '--------- no answer --> read again and again --> saved, or no effect
//! ```
//!
//! **The switch always shows what the server said last**, never what the user wants. The words are for people who do not know
//! how the filter works: a cell of the mask is a "square", and nothing is said about how long the learning still takes, because
//! that depends on what will move (ADR 0017 section 12).

use crate::api::client::{ApiError, CallFailure};
use crate::api::types::{
    CountsDto, MaskState, ModeProgressDto, MotionMaskDto, MotionMaskRequest, NotAnalysed,
    ProgressDto,
};
use crate::recent::start_text;
use crate::settings::{Fact, grouped};
use crate::verdict::FilterReason;

/// Element ids of the page that browser tests drive. A rename is a breaking change for those tests.
pub mod hooks {
    /// The page `<section>`. Carries `data-camera-id`.
    pub const PAGE: &str = "filter-page";
    /// What the page cannot show and why: always present, `hidden` while there is nothing to say.
    pub const NOTICE: &str = "filter-notice";
    /// The retry button, present only when trying again can help.
    pub const RETRY: &str = "filter-retry";
    /// What the filter does now. Carries `data-state`, the name of the state or, if nothing is analysed, of the cause.
    pub const STATE: &str = "filter-state";
    /// The switch, a `<button role="switch">`: only for an admin.
    pub const SWITCH: &str = "filter-switch";
    /// How the latest change went: always present for an admin, with `data-change`.
    pub const CHANGE: &str = "filter-change";
    /// How far the learning is.
    pub const PROGRESS: &str = "filter-progress";
    /// The counts of the events.
    pub const COUNTS: &str = "filter-counts";
}

/// The name of the filter: the heading of its page and the text of the links to it.
pub const NAME: &str = "False-alarm filter";

/// The pause before the page looks again while something is under way ([`Page::next`]).
pub const POLL_MS: i32 = 3_000;

/// How long the page waits for an answer. The server answers a change after 5 s at the latest, also if it has no result.
pub const ANSWER_TIMEOUT_MS: i32 = 15_000;

/// After an unanswered change, so many reads must show the old state before the page says that it had no effect. Together they
/// take longer than the 5 s in which the server begins a change or drops it.
const OLD_LOOKS: u8 = 3;

/// The most hours with movement that a square needs before it can be learned (ADR 0017 section 4).
const HOURS_NEEDED: u32 = 6;

/// Hours of video before which nothing can be learned.
const FIRST_LEARNED: u64 = 24;

/// Whether a user of `role` gets the switch. The server decides again.
#[must_use]
pub fn may_switch(role: &str) -> bool {
    role == "admin"
}

/// Why the filter could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailure {
    /// No camera has the id.
    UnknownCamera,
    /// The camera was changed while the service ran.
    NeedsRestart,
    /// No answer.
    NoConnection,
    /// The server cannot tell for now.
    Unavailable,
    /// Any other answer.
    Unexpected,
}

impl From<&ApiError> for ReadFailure {
    fn from(error: &ApiError) -> Self {
        match error {
            // 400: the text of the address is no id at all.
            ApiError::Status(400 | 404) | ApiError::InvalidPathParam(_) => Self::UnknownCamera,
            ApiError::Status(409) => Self::NeedsRestart,
            ApiError::Transport(_) => Self::NoConnection,
            ApiError::Status(503) => Self::Unavailable,
            _ => Self::Unexpected,
        }
    }
}

impl ReadFailure {
    /// The failure in words.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::UnknownCamera => {
                "There is no camera at this address. The Cameras page lists them all."
            }
            Self::NeedsRestart => {
                "This camera was added or changed while Wardenlens was running. Restart the service on the server to see its filter."
            }
            Self::NoConnection => {
                "No connection to the server. Check the network of this device and try again."
            }
            Self::Unavailable => {
                "The server cannot read the filter of this camera just now. Try again in a moment."
            }
            Self::Unexpected => "Could not read the filter of this camera.",
        }
    }

    /// Whether the same can work later. If not, nothing that was read before is true any more.
    #[must_use]
    pub const fn can_retry(self) -> bool {
        !matches!(self, Self::UnknownCamera | Self::NeedsRestart)
    }
}

/// How far a press of the switch has come.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Change {
    #[default]
    None,
    /// On its way.
    Saving(bool),
    /// Refused because the page was not up to date: waits for the newest state.
    Outdated(bool),
    /// It may still come.
    Unconfirmed {
        wanted: bool,
        /// Of the state in which it was pressed.
        revision: Option<String>,
        /// How many reads have shown the old state since.
        looks: u8,
    },
    Saved(bool),
    AlreadySo(bool),
    AskAgain(bool),
    NoEffect,
    Refused(&'static str),
}

/// What the page does next by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Nothing: what it shows stays until the user does something.
    Nothing,
    /// It reads at once.
    Read,
    /// It reads after [`POLL_MS`].
    ReadLater,
}

/// Names a read. Only the latest one counts, and only if no change was begun or answered since: another could still show the
/// state before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

/// Everything the page knows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    mask: Option<MotionMaskDto>,
    /// When `mask` was read.
    read_at: i64,
    failure: Option<ReadFailure>,
    change: Change,
    /// The switch as it was last known.
    is_on: Option<bool>,
    latest: u64,
}

impl Page {
    /// Whether nothing has been answered yet.
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        self.mask.is_none() && self.failure.is_none()
    }

    /// The filter as it was read last.
    #[must_use]
    pub const fn mask(&self) -> Option<&MotionMaskDto> {
        self.mask.as_ref()
    }

    /// Why the last read failed.
    #[must_use]
    pub const fn failure(&self) -> Option<ReadFailure> {
        self.failure
    }

    /// The switch as the server told it last; `None` while it has not.
    #[must_use]
    pub const fn is_on(&self) -> Option<bool> {
        self.is_on
    }

    /// Whether the switch can be pressed.
    #[must_use]
    pub fn can_press(&self) -> bool {
        self.request().is_some()
    }

    const fn is_pending(&self) -> bool {
        matches!(
            self.change,
            Change::Saving(_) | Change::Outdated(_) | Change::Unconfirmed { .. }
        )
    }

    const fn ticket(&mut self) -> Ticket {
        self.latest = self.latest.wrapping_add(1);
        Ticket(self.latest)
    }

    /// A read begins. Not while a change is on its way, whose answer tells more.
    #[must_use]
    pub const fn read_started(&mut self) -> Option<Ticket> {
        if matches!(self.change, Change::Saving(_)) {
            return None;
        }
        Some(self.ticket())
    }

    /// Whether nothing newer has begun since `ticket`.
    #[must_use]
    pub fn is_latest(&self, ticket: Ticket) -> bool {
        ticket == Ticket(self.latest)
    }

    /// The read of `ticket` has ended, at the time `now_ms`.
    pub fn read_ended(
        &mut self,
        ticket: Ticket,
        result: Result<MotionMaskDto, ReadFailure>,
        now_ms: i64,
    ) {
        if !self.is_latest(ticket) {
            return;
        }
        match result {
            Ok(mask) => {
                self.change = std::mem::take(&mut self.change).after_read(&mask, self.is_on);
                self.show(mask, now_ms);
            }
            Err(failure) => self.fail(failure),
        }
    }

    fn show(&mut self, mask: MotionMaskDto, now_ms: i64) {
        self.failure = None;
        self.is_on = mask.filter.or(self.is_on);
        self.mask = Some(mask);
        self.read_at = now_ms;
    }

    fn fail(&mut self, failure: ReadFailure) {
        self.failure = Some(failure);
        if !failure.can_retry() {
            (self.mask, self.is_on, self.change) = (None, None, Change::None);
        }
    }

    /// The other position of the switch, with everything else as it was read; `None` while that cannot be asked for.
    fn request(&self) -> Option<MotionMaskRequest> {
        if self.is_pending() {
            return None;
        }
        let mask = self.mask.as_ref()?;
        Some(MotionMaskRequest {
            revision: mask.revision.clone()?,
            read_in_block: mask.read_in_block?,
            filter: !mask.filter?,
            added: mask.added.clone()?,
            removed: mask.removed.clone()?,
            locked: mask.locked.clone()?,
        })
    }

    /// The user presses the switch. What to send; `None` if it cannot be pressed now.
    #[must_use]
    pub fn press(&mut self) -> Option<MotionMaskRequest> {
        let request = self.request()?;
        let _ = self.ticket(); // a read on its way does not count any more
        self.change = Change::Saving(request.filter);
        Some(request)
    }

    /// The change that was on its way has ended, at the time `now_ms`.
    pub fn press_ended(&mut self, result: Result<MotionMaskDto, CallFailure>, now_ms: i64) {
        let Change::Saving(wanted) = self.change else {
            return;
        };
        match result {
            Ok(mask) => {
                self.change = Change::Saved(wanted);
                self.is_on = Some(wanted);
                self.show(mask, now_ms);
            }
            Err(failure) if failure.error == ApiError::Status(404) => {
                self.fail(ReadFailure::UnknownCamera);
            }
            Err(failure) => {
                let revision = self.mask.as_ref().and_then(|mask| mask.revision.clone());
                self.change = Change::after_failure(wanted, revision, &failure);
            }
        }
    }

    /// What the page does next.
    #[must_use]
    pub fn next(&self) -> Next {
        let Some(mask) = &self.mask else {
            return Next::Nothing;
        };
        let is_under_way =
            mask.state == MaskState::Loading || mask.cause == Some(NotAnalysed::WarmingUp);
        match self.change {
            Change::Saving(_) => Next::Nothing,
            // After a read that failed it waits like the others.
            Change::Outdated(_) if self.failure.is_none() && mask.state != MaskState::Loading => {
                Next::Read
            }
            Change::Outdated(_) | Change::Unconfirmed { .. } => Next::ReadLater,
            _ if is_under_way => Next::ReadLater,
            _ => Next::Nothing,
        }
    }

    /// The value of the `data-change` attribute.
    #[must_use]
    pub const fn change_name(&self) -> &'static str {
        match self.change {
            Change::None => "none",
            Change::Saving(_) => "saving",
            Change::Outdated(_) => "outdated",
            Change::Unconfirmed { .. } => "unconfirmed",
            Change::Saved(_) => "saved",
            Change::AlreadySo(_) => "already-so",
            Change::AskAgain(_) => "ask-again",
            Change::NoEffect => "no-effect",
            Change::Refused(_) => "refused",
        }
    }

    /// Whether the change has failed, for the colour of its text.
    #[must_use]
    pub const fn has_failed(&self) -> bool {
        matches!(self.change, Change::NoEffect | Change::Refused(_))
    }

    /// How the latest change went, in words; empty when there is nothing to say.
    #[must_use]
    pub const fn change_text(&self) -> &'static str {
        match self.change {
            Change::None => "",
            Change::Saving(true) => "Switching on\u{2026}",
            Change::Saving(false) => "Switching off\u{2026}",
            Change::Outdated(_) => {
                "Not changed: this page was not up to date. Looking for the newest state\u{2026}"
            }
            Change::Unconfirmed { .. } => {
                "The server has not said yet whether the change is saved. It may still come. This page keeps looking and tells you."
            }
            Change::Saved(true) => "Saved: the filter is on.",
            Change::Saved(false) => "Saved: the filter is off.",
            Change::AlreadySo(true) => "The filter was switched on in the meantime.",
            Change::AlreadySo(false) => "The filter was switched off in the meantime.",
            Change::AskAgain(true) => {
                "Not changed: this page was not up to date. It is now. Do you still want to switch the filter on? Then use the switch again."
            }
            Change::AskAgain(false) => {
                "Not changed: this page was not up to date. It is now. Do you still want to switch the filter off? Then use the switch again."
            }
            Change::NoEffect => {
                "The change had no effect. Use the switch again if you still want it."
            }
            Change::Refused(why) => why,
        }
    }

    /// When what is shown was read.
    #[must_use]
    pub fn as_of(&self) -> String {
        let time = start_text(self.read_at);
        if self.next() == Next::Nothing {
            format!("As of {time}. Reload the page to update.")
        } else {
            format!("As of {time}. This page updates by itself.")
        }
    }
}

impl Change {
    /// The server has answered a change with a failure, or not at all.
    fn after_failure(wanted: bool, revision: Option<String>, failure: &CallFailure) -> Self {
        let code = failure.code.as_deref();
        match (&failure.error, code) {
            (ApiError::Status(409), _) => Self::Outdated(wanted),
            (ApiError::Status(403), Some("forbidden")) => {
                Self::Refused("Not changed: only an administrator can switch the filter.")
            }
            // The page has a new token by now if the old one was the reason.
            (ApiError::Status(403), _) => {
                Self::Refused("Not changed: the server refused the request. Try again.")
            }
            (ApiError::Status(503), Some("unavailable")) => Self::Refused(
                "Not changed: the server cannot save it just now. Try again in a moment.",
            ),
            (
                ApiError::Status(500..)
                | ApiError::Transport(_)
                | ApiError::Decode
                | ApiError::TooLarge,
                _,
            ) => Self::Unconfirmed {
                wanted,
                revision,
                looks: 0,
            },
            _ => Self::Refused("Not changed: the server did not accept the change."),
        }
    }

    /// The page has read `mask`; the switch was `was_on` before.
    fn after_read(self, mask: &MotionMaskDto, was_on: Option<bool>) -> Self {
        let is_loading = mask.state == MaskState::Loading;
        match (self, mask.filter) {
            (pending @ (Self::Outdated(_) | Self::Unconfirmed { .. }), None) if is_loading => {
                pending
            }
            // What is stored cannot be read, so there is nothing to ask for either.
            (Self::Outdated(_) | Self::Unconfirmed { .. }, None) => Self::NoEffect,
            (Self::Outdated(wanted), Some(is_on)) if is_on == wanted => Self::AlreadySo(wanted),
            (Self::Outdated(wanted), Some(_)) => Self::AskAgain(wanted),
            (Self::Unconfirmed { wanted, .. }, Some(is_on)) if is_on == wanted => {
                Self::Saved(wanted)
            }
            (
                Self::Unconfirmed {
                    wanted,
                    revision,
                    looks,
                },
                Some(_),
            ) => {
                let looks = looks.saturating_add(1);
                if looks >= OLD_LOOKS || revision != mask.revision {
                    Self::NoEffect
                } else {
                    Self::Unconfirmed {
                        wanted,
                        revision,
                        looks,
                    }
                }
            }
            // It speaks of a position that the switch has left.
            (_, Some(is_on)) if was_on.is_some_and(|was_on| was_on != is_on) => Self::None,
            (other, _) => other,
        }
    }
}

/// What the filter does now, in words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateText {
    /// The value of the `data-state` attribute.
    pub name: &'static str,
    /// In one or two words.
    pub title: &'static str,
    /// What it means for the user.
    pub text: &'static str,
}

/// What `mask` does now.
#[must_use]
pub const fn state_text(mask: &MotionMaskDto) -> StateText {
    let (name, title, text) = match mask.state {
        MaskState::Loading => (
            "loading",
            "Getting ready",
            "The server is still finding out what is saved for this camera. Until then every event is shown and the filter cannot be switched.",
        ),
        MaskState::AreasUnreadable => (
            "areas_unreadable",
            "Not working",
            "The server cannot read what is saved for the filter of this camera. Every event is shown and the filter cannot be switched. The log of the service says what to do.",
        ),
        MaskState::NotAnalysed => return cause_text(mask.cause),
        MaskState::Off => (
            "off",
            "Off",
            "The filter is switched off, so every event of this camera is shown. It goes on learning.",
        ),
        MaskState::TooLarge => (
            "too_large",
            "Not filtering",
            "The ignored areas cover more than a quarter of the picture. A person could be missed there, so no event is hidden as usual movement.",
        ),
        MaskState::Learning => (
            "learning",
            "Learning",
            "The filter learns where movement is usual, such as a tree in the wind. It has no such place yet, so no event is hidden as usual movement.",
        ),
        MaskState::Active => (
            "active",
            "Active",
            "Events with nothing but usual movement, such as a tree in the wind, are hidden. \"Show filtered\" on the Recent page lists them.",
        ),
    };
    StateText { name, title, text }
}

const fn cause_text(cause: Option<NotAnalysed>) -> StateText {
    let (name, text) = match cause {
        None => (
            "not_analysed",
            "The video of this camera is not being checked, so every event is shown.",
        ),
        Some(NotAnalysed::Disabled) => (
            "disabled",
            "Checking the video is switched off in the configuration of the server, for all cameras. So every event is shown.",
        ),
        Some(NotAnalysed::NoSubStream) => (
            "no_sub_stream",
            "The filter needs the second, smaller video stream of the camera, and none is set up for this one. So every event is shown.",
        ),
        Some(NotAnalysed::CodecUnsupported) => (
            "codec_unsupported",
            "The filter can only read H.264 video, and the second, smaller stream of this camera sends something else. So every event is shown. You may be able to change it in the settings of the camera.",
        ),
        Some(NotAnalysed::SourceDown) => (
            "source_down",
            "The second, smaller video stream of the camera does not arrive. Every event is shown until it is back.",
        ),
        Some(NotAnalysed::DecoderMissing) => (
            "decoder_missing",
            "The program that reads the video for the filter is not installed on the server. So every event is shown.",
        ),
        Some(NotAnalysed::SandboxUnavailable) => (
            "sandbox_unavailable",
            "The server cannot shut in the program that reads the video for the filter, and does not run it without that protection. So every event is shown.",
        ),
        Some(NotAnalysed::DecoderFailed) => (
            "decoder_failed",
            "The program that reads the video for the filter has failed. The server starts it again by itself. Every event is shown until then.",
        ),
        Some(NotAnalysed::WarmingUp) => {
            return StateText {
                name: "warming_up",
                title: "Starting",
                text: "The filter has just begun to watch this camera. Every event is shown until it has seen enough.",
            };
        }
    };
    StateText {
        name,
        title: "Not working",
        text,
    }
}

/// What to add if the switch is off and the state speaks of something else.
#[must_use]
pub fn also_off(mask: &MotionMaskDto) -> Option<&'static str> {
    (mask.filter == Some(false) && mask.state != MaskState::Off)
        .then_some("The filter is also switched off.")
}

/// `1 hour`, `2 hours`.
fn counted(count: u64, one: &str, more: &str) -> String {
    let word = if count == 1 { one } else { more };
    format!("{} {word}", grouped(count))
}

/// How far the learning is: only the sentences of ADR 0017 section 12.
#[must_use]
pub fn progress_lines(progress: Option<&ProgressDto>) -> Vec<String> {
    let Some(progress) = progress else {
        return vec!["It is not known how far the learning is.".to_owned()];
    };
    let hours = u64::from(progress.blocks)
        .saturating_mul(8)
        .saturating_add(progress.hours.into());
    let watched = if hours == 0 {
        counted(
            u64::from(progress.slots).saturating_mul(5),
            "minute",
            "minutes",
        )
    } else {
        counted(hours, "hour", "hours")
    };
    let mut lines = vec![format!("{watched} of video watched.")];
    if hours < FIRST_LEARNED {
        lines.push(format!(
            "A place can be learned after {FIRST_LEARNED} hours of video at the earliest."
        ));
    }
    lines.push(mode_line("By day", &progress.day));
    lines.push(mode_line("In infrared, at night", &progress.infrared));
    lines
}

fn mode_line(mode: &str, of: &ModeProgressDto) -> String {
    let squares = |count: u32| counted(count.into(), "square", "squares");
    let others = |count: u32| counted(count.into(), "more square has", "more squares have");
    let learned = match of.learned_cells {
        0 => "nothing learned yet".to_owned(),
        count => format!("{} learned", squares(count)),
    };
    let moved = match of.moved_cells {
        0 => "Nothing else has moved often enough to count.".to_owned(),
        count => format!("{} moved.", others(count)),
    };
    let furthest = match of.most_hours {
        0 => String::new(),
        hours @ 1..HOURS_NEEDED => {
            format!(" The furthest has {hours} of the {HOURS_NEEDED} hours it needs.")
        }
        HOURS_NEEDED.. => {
            " The furthest has enough hours. It is learned with another hour of motion, if its first one is then about a day of video back."
                .to_owned()
        }
    };
    format!("{mode}: {learned}. {moved}{furthest}")
}

/// How many events ended how.
#[must_use]
pub fn count_facts(counts: &CountsDto) -> Vec<Fact> {
    let fact = |label, count| Fact {
        label,
        value: grouped(count),
    };
    let hidden = |reason: FilterReason, count| fact(hidden_label(reason), count);
    vec![
        fact("Shown: no false alarm", counts.real),
        hidden(FilterReason::UsualMotion, counts.filtered.usual_motion),
        hidden(FilterReason::Streak, counts.filtered.streak),
        hidden(FilterReason::LightChange, counts.filtered.light_change),
        fact("Shown: not judged, or in doubt", counts.none),
    ]
}

const fn hidden_label(reason: FilterReason) -> &'static str {
    match reason {
        FilterReason::UsualMotion => "Hidden: movement that is usual here",
        FilterReason::Streak => "Hidden: probably an insect or rain close to the camera",
        FilterReason::LightChange => "Hidden: only the light changed",
    }
}

/// Since when the events are counted.
#[must_use]
pub fn since_text(counts: &CountsDto) -> String {
    let since = counts
        .since
        .map_or_else(String::new, |ms| format!(", {}", start_text(ms)));
    format!("Since the service started{since}. An event is counted when it has ended.")
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "event_filter_tests.rs"]
mod tests;
