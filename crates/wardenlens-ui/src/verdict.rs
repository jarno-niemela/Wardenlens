//! What an event's verdict means to a page (ADR 0017 sections 6 and 7; task #823): whether it is a false alarm, why, which of
//! two copies of an event knows more, and the words a card shows. Pure.
//!
//! **When the page cannot tell, the event is shown.** No verdict (a server from before the video analysis), a value this page
//! does not know, and a false alarm without a reason this page knows all read as [`Verdict::None`].

use crate::api::types::EventDto;

/// Why an event is a false alarm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterReason {
    /// Only movement that is usual there, such as a tree.
    UsualMotion,
    /// Something small and fast close to the lens.
    Streak,
    /// The light changed and nothing moved.
    LightChange,
    /// Everything that moved was where the user does not watch (#942).
    NotWatched,
}

impl FilterReason {
    /// Every reason with its wire name.
    pub const ALL: [(&'static str, Self); 4] = [
        ("usual_motion", Self::UsualMotion),
        ("streak", Self::Streak),
        ("light_change", Self::LightChange),
        ("not_watched", Self::NotWatched),
    ];

    /// The reason in words, for a card.
    pub const fn text(self) -> &'static str {
        match self {
            Self::UsualMotion => "movement that is usual here",
            Self::Streak => "probably an insect or rain close to the camera",
            Self::LightChange => "only the light changed",
            Self::NotWatched => "only in an area you do not watch",
        }
    }
}

/// What is thought of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// Being judged: shown, with "checking".
    Pending,
    /// A false alarm: shown on request only.
    Filtered(FilterReason),
    /// Not judged, in doubt, or not readable for this page: shown.
    None,
    /// Not a false alarm, for good.
    Real,
}

impl Verdict {
    /// The verdict of `event`.
    pub fn of(event: &EventDto) -> Self {
        match event.verdict.as_deref() {
            Some("pending") => Self::Pending,
            Some("real") => Self::Real,
            Some("filtered") => FilterReason::ALL
                .into_iter()
                .find(|(wire, _)| event.filter_reason.as_deref() == Some(*wire))
                .map_or(Self::None, |(_, reason)| Self::Filtered(reason)),
            _ => Self::None,
        }
    }

    /// Whether the event is a false alarm.
    pub const fn is_filtered(self) -> bool {
        matches!(self, Self::Filtered(_))
    }

    /// Whether the server cuts a recap of an event with this verdict (ADR 0017 section 7): not of a false alarm, nor of one that
    /// is still being judged.
    pub const fn recap_eligible(self) -> bool {
        matches!(self, Self::None | Self::Real)
    }

    /// The later of two verdicts on one event.
    #[must_use]
    pub const fn later(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }

    /// How far the judgement has come. The server only ever moves an event up this scale (ADR 0017 section 6, "Allowed
    /// changes"), so of two copies of one event the higher one is the later one, whichever way and in whichever order they came.
    const fn rank(self) -> u8 {
        match self {
            Self::Pending => 0,
            // It says that nothing moved anywhere else, so another reason is the later one.
            Self::Filtered(FilterReason::NotWatched) => 1,
            Self::Filtered(_) => 2,
            Self::None => 3,
            Self::Real => 4,
        }
    }
}

/// Gives `event` the verdict of `other`, another copy of the same event, if that one is later.
pub fn take_later_verdict(event: &mut EventDto, other: &EventDto) {
    let held = Verdict::of(event);
    if held.later(Verdict::of(other)) != held {
        event.verdict.clone_from(&other.verdict);
        event.filter_reason.clone_from(&other.filter_reason);
    }
}

/// The words a card adds for the verdict of `event`; `None` when there is nothing to say.
pub fn mark_text(event: &EventDto) -> Option<String> {
    match Verdict::of(event) {
        Verdict::Pending => Some("checking".to_owned()),
        Verdict::Filtered(reason) => Some(format!("Filtered: {}", reason.text())),
        Verdict::None | Verdict::Real => None,
    }
}

#[cfg(test)]
#[path = "verdict_tests.rs"]
mod tests;
