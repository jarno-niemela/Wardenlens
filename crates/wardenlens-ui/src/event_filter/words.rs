//! The words of the page: what the filter does now, how far the learning is, and the counts.

use crate::api::types::{
    CountsDto, MaskState, ModeProgressDto, MotionMaskDto, NotAnalysed, ProgressDto,
};
use crate::recent::start_text;
use crate::settings::{Fact, grouped};
use crate::verdict::FilterReason;

/// The most hours with movement that a square needs before it can be learned (ADR 0017 section 4).
const HOURS_NEEDED: u32 = 6;

/// Hours of video before which nothing can be learned.
const FIRST_LEARNED: u64 = 24;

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
            "The server cannot read what is saved for the filter of this camera. Every event is shown and the filter cannot be switched. The log of the service says why, and what to do.",
        ),
        MaskState::NotAnalysed => return cause_text(mask.cause),
        MaskState::Off => (
            "off",
            "Off",
            "The filter is switched off, so every new event of this camera is shown. What was hidden before stays hidden on the Recent page. The filter goes on learning.",
        ),
        MaskState::TooLarge => (
            "too_large",
            "Not filtering",
            "The ignored areas cover more than a quarter of the picture. A person could be missed there, so no event is hidden as usual movement.",
        ),
        MaskState::Learning => (
            "learning",
            "Learning",
            "The filter learns where movement is usual, such as a tree in the wind. No such place is in use at the moment, so no event is hidden as usual movement. Normal and infrared pictures are learned separately.",
        ),
        MaskState::Active => (
            "active",
            "Active",
            "Events with nothing but usual movement, such as a tree in the wind, are hidden. \"Show filtered\" on the Recent page lists the latest. In rare cases a person who stays in such a place can be hidden too.",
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
            "The filter can only read H.264 video without B-frames. The second, smaller stream of this camera is of another kind or has B-frames. So every event is shown. You may be able to change it in the settings of the camera.",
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
            "The program that reads the video for the filter has failed, so every event is shown. The server usually starts it again by itself. If this stays, look at the log of the service and restart the service.",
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

/// That a part of the picture is not watched, and what follows from it; `None` if all of it is, or if it is not known.
#[must_use]
pub fn not_watched_text(mask: &MotionMaskDto) -> Option<String> {
    let count = mask.not_watched.as_ref()?.len();
    let squares = match count {
        0 => return None,
        1 => "1 square of the picture is".to_owned(),
        count => format!("{count} squares of the picture are"),
    };
    let follows = match mask.state {
        MaskState::Active | MaskState::Learning => {
            "Who moves only there is not reported, people neither."
        }
        MaskState::TooLarge => "That has no effect while the ignored areas are too large.",
        MaskState::Off => "That has no effect while the filter is switched off.",
        MaskState::NotAnalysed | MaskState::Loading | MaskState::AreasUnreadable => {
            "That has no effect while the video is not being checked."
        }
    };
    Some(format!("{squares} not watched. {follows}"))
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
        hidden(FilterReason::NotWatched, counts.filtered.not_watched),
        fact("Shown: not judged, or in doubt", counts.none),
    ]
}

const fn hidden_label(reason: FilterReason) -> &'static str {
    match reason {
        FilterReason::UsualMotion => "Hidden: movement that is usual here",
        FilterReason::Streak => "Hidden: probably an insect or rain close to the camera",
        FilterReason::LightChange => "Hidden: only the light changed",
        FilterReason::NotWatched => "Hidden: only in an area you do not watch",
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
#[path = "words_tests.rs"]
mod tests;
