//! "Not a false alarm" on a card of the Recent page (ADR 0017 section 7, #841): who is offered it, on which event, what is said
//! while it is saved and when that fails, and where the mask of the camera is. Pure; `recent_page.rs` draws it.

use crate::api::client::ApiError;
use crate::api::types::EventDto;
use crate::verdict::{FilterReason, Verdict};

/// The button's words.
pub const LABEL: &str = "Not a false alarm";

/// How far the correction of one card is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Correction {
    /// Not asked for on this card.
    #[default]
    Idle,
    /// On its way: a second click does nothing.
    Saving,
    /// Stored.
    Saved,
    /// Not stored, or not known to be, in words. The card is as it was, and the button can be used again.
    Failed(&'static str),
}

impl Correction {
    /// The state after a request.
    pub fn after<T>(result: &Result<T, ApiError>) -> Self {
        match result {
            Ok(_) => Self::Saved,
            Err(error) => Self::Failed(failure_text(error)),
        }
    }

    /// What to show on a card whose event is real by now (`is_real`) or not: a request that failed or was never answered does not
    /// matter once the event is what the user wanted.
    #[must_use]
    pub const fn shown(self, is_real: bool) -> Self {
        match self {
            Self::Failed(_) if is_real => Self::Saved,
            other => other,
        }
    }

    /// What the card says; empty when there is nothing to say.
    pub const fn text(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Saving => "Saving\u{2026}",
            Self::Saved => "Saved: not a false alarm.",
            Self::Failed(why) => why,
        }
    }

    /// The value of the card's `data-correction` attribute.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Saving => "saving",
            Self::Saved => "saved",
            Self::Failed(_) => "failed",
        }
    }
}

/// Whether a user of `role` can say of `event` that it is no false alarm. The server decides again.
pub fn is_offered(role: &str, event: &EventDto) -> bool {
    role == "admin" && Verdict::of(event).is_filtered()
}

/// Why saying so does not help for the next event like this one, and the words of the link to what does: for an event that was
/// hidden because of an area the user has drawn.
pub fn cause_text(event: &EventDto) -> Option<(&'static str, &'static str)> {
    (Verdict::of(event) == Verdict::Filtered(FilterReason::NotWatched)).then_some((
        "It was hidden because it moved only in an area that is set as not watched. The next event like this is hidden too, until that area is changed.",
        "Change the area",
    ))
}

/// Why it was not stored, as far as the user can do something about it.
fn failure_text(error: &ApiError) -> &'static str {
    match error {
        ApiError::Status(404) => "Not saved: the event is no longer stored.",
        ApiError::Status(409) => "Not saved: events of this kind are not judged.",
        // Also a token that is no longer good: the client has fetched a new one by now.
        ApiError::Status(403) => {
            "Not saved: the server refused it. Try again, or ask an administrator."
        }
        // Without an answer that can be read, or with `not_known_yet`, it may be stored all the same. The socket tells then, and
        // saying it twice does no harm.
        _ => "No confirmation that it was saved. Try again.",
    }
}

/// The address of the page that shows what is learned of `camera` as usual motion. `None` for a text that is no id of a camera.
pub fn mask_link(camera: &str) -> Option<String> {
    crate::routes::filter_path(camera)
}

#[cfg(test)]
#[path = "review_tests.rs"]
mod tests;
