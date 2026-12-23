//! The pure half of the user's preferences (task #781): the limits of each field, the one copy the pages share and the form
//! that edits it.
//!
//! No browser type, so the native tests run exactly the code the pages run. [`Shared`] is the only place the application
//! keeps the saved preferences: the Live page draws from it and the Settings page edits it, so neither can overwrite the
//! other with an older copy.

use crate::api::client::ApiError;
use crate::api::types::Preferences;

mod form;

pub use form::{Form, SaveStatus};

/// One preference: exactly the fields of the preferences route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// `grid_max`.
    GridMax,
    /// `tile_min_width`.
    TileMinWidth,
    /// `tile_min_height`.
    TileMinHeight,
    /// `recent_motion_minutes`.
    RecentMotionMinutes,
    /// `recap_speed`.
    RecapSpeed,
}

impl Field {
    /// Every field, in the order of the form.
    pub const ALL: [Self; 5] = [
        Self::GridMax,
        Self::TileMinWidth,
        Self::TileMinHeight,
        Self::RecentMotionMinutes,
        Self::RecapSpeed,
    ];

    /// The inclusive range the server accepts. The only statement of the limits in the UI; a test compares it with the
    /// server's (`wardenlens_core::preferences`), which this crate may not depend on (ADR 0010 section 1).
    #[must_use]
    pub const fn range(self) -> (u32, u32) {
        match self {
            Self::GridMax => (1, 16),
            Self::TileMinWidth => (160, 1280),
            Self::TileMinHeight => (90, 720),
            Self::RecentMotionMinutes => (1, 120),
            Self::RecapSpeed => (1, 8),
        }
    }

    /// The field's name on the wire, which is also its `<input>` name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::GridMax => "grid_max",
            Self::TileMinWidth => "tile_min_width",
            Self::TileMinHeight => "tile_min_height",
            Self::RecentMotionMinutes => "recent_motion_minutes",
            Self::RecapSpeed => "recap_speed",
        }
    }

    /// The label of the input.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::GridMax => "Most cameras in the grid",
            Self::TileMinWidth => "Smallest tile width (pixels)",
            Self::TileMinHeight => "Smallest tile height (pixels)",
            Self::RecentMotionMinutes => "Recent motion (minutes)",
            Self::RecapSpeed => "Recap speed (times real time)",
        }
    }

    /// What the setting does, with its range.
    #[must_use]
    pub fn hint(self) -> String {
        let what = match self {
            Self::GridMax => "The Live page shows at most this many cameras at once.",
            Self::TileMinWidth | Self::TileMinHeight => {
                "The Live page shows fewer cameras rather than make a tile smaller than this."
            }
            Self::RecentMotionMinutes => {
                "How long after its motion ended a camera still counts as recent on the Live page."
            }
            Self::RecapSpeed => "How fast the recap of a motion plays in its tile.",
        };
        let (low, high) = self.range();
        format!("{what} {low} to {high}.")
    }

    /// The field's value in `preferences`.
    #[must_use]
    pub const fn of(self, preferences: &Preferences) -> u32 {
        match self {
            Self::GridMax => preferences.grid_max,
            Self::TileMinWidth => preferences.tile_min_width,
            Self::TileMinHeight => preferences.tile_min_height,
            Self::RecentMotionMinutes => preferences.recent_motion_minutes,
            Self::RecapSpeed => preferences.recap_speed,
        }
    }

    /// The value `text` stands for: decimal digits only (spaces around them are ignored), in range.
    #[must_use]
    pub fn parse(self, text: &str) -> Option<u32> {
        let (low, high) = self.range();
        number(text).filter(|value| (low..=high).contains(value))
    }
}

/// The number `text` stands for, whatever its range: decimal digits only, spaces around them ignored.
fn number(text: &str) -> Option<u32> {
    let digits = text.trim();
    // `u32::from_str` also takes a leading `+`.
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// A read of the preferences: its place among the reads, and which saves it had seen when it started
/// ([`Shared::read_started`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadTicket {
    saves: u64,
    read: u64,
}

/// The latest save, once it has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EndedSave {
    /// The values that were sent.
    sent: Preferences,
    /// The saved values when they were sent: where the two differ is what the user changed.
    before: Option<Preferences>,
    result: Result<(), SaveFailure>,
}

/// The saved preferences as far as the application knows them, and how the latest save ended, for every page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared {
    saved: Option<Preferences>,
    saving: bool,
    /// Moves when a save starts and when the server has, or may have, stored one.
    saves: u64,
    /// The reads started so far, and the newest one that was accepted.
    reads: u64,
    accepted: u64,
    /// The latest save, from its end until the next one starts. The page that sent it may be gone by then.
    ended: Option<EndedSave>,
    /// Moves when `ended` gets something new to say, so that a form takes each result once.
    results: u64,
}

impl Shared {
    /// The saved preferences; `None` until a read has succeeded.
    #[must_use]
    pub const fn saved(&self) -> Option<&Preferences> {
        self.saved.as_ref()
    }

    /// Whether a save is on its way.
    #[must_use]
    pub const fn saving(&self) -> bool {
        self.saving
    }

    /// A read starts.
    #[must_use]
    pub const fn read_started(&mut self) -> ReadTicket {
        self.reads = self.reads.wrapping_add(1);
        ReadTicket {
            saves: self.saves,
            read: self.reads,
        }
    }

    /// A read answered. It is dropped when a save has started or was stored since the read started (the answer may be older
    /// than what was saved), and when a read that started later has answered already.
    ///
    /// After a save whose answer never arrived, the read tells whether the server has its values.
    pub fn read_answered(&mut self, ticket: ReadTicket, answer: Preferences) {
        if ticket.saves != self.saves || ticket.read <= self.accepted {
            return;
        }
        self.accepted = ticket.read;
        if let Some(ended) = &mut self.ended
            && let Err(SaveFailure::Unconfirmed | SaveFailure::NotStored) = ended.result
        {
            let result = if ended.sent == answer {
                Ok(())
            } else {
                Err(SaveFailure::NotStored)
            };
            if ended.result != result {
                ended.result = result;
                self.results = self.results.wrapping_add(1);
            }
        }
        self.saved = Some(answer);
    }

    /// A save starts. `false`, and nothing starts, while another one is on its way: the server could finish them in either
    /// order.
    #[must_use]
    pub fn save_started(&mut self) -> bool {
        if self.saving {
            return false;
        }
        self.saving = true;
        self.saves = self.saves.wrapping_add(1);
        self.ended = None;
        true
    }

    /// The save ended: `stored` is what the server says it stored, `None` when the save failed ([`Self::save_failed`] also
    /// keeps why).
    pub fn save_ended(&mut self, stored: Option<Preferences>) {
        self.saving = false;
        if let Some(stored) = stored {
            self.saves = self.saves.wrapping_add(1);
            self.end(stored.clone(), Ok(()));
            self.saved = Some(stored);
        }
    }

    /// The save of `sent` failed. The values and the reason are kept until the next save starts, so that a form made later can
    /// report them.
    pub fn save_failed(&mut self, sent: Preferences, failure: SaveFailure) {
        self.save_ended(None);
        if failure == SaveFailure::Unconfirmed {
            // The server may have stored it: a read that started before now may not have seen that.
            self.saves = self.saves.wrapping_add(1);
        }
        self.end(sent, Err(failure));
    }

    fn end(&mut self, sent: Preferences, result: Result<(), SaveFailure>) {
        self.ended = Some(EndedSave {
            sent,
            before: self.saved.clone(),
            result,
        });
        self.results = self.results.wrapping_add(1);
    }
}

/// Why a save did not succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFailure {
    /// The server refused the values (`422`).
    Values,
    /// The server refused the request (`403`), for example after the session's token was renewed.
    Refused,
    /// The server cannot save now (`503`).
    Unavailable,
    /// No usable answer, or none in time: the values may or may not have been saved.
    Unconfirmed,
    /// No usable answer, and a read since then shows that the server has other values.
    NotStored,
    /// Anything else.
    Other,
}

impl SaveFailure {
    /// The reason in the error of the save call. A `401` has already ended the session.
    #[must_use]
    pub const fn from_error(error: &ApiError) -> Self {
        match error {
            ApiError::Status(422) => Self::Values,
            ApiError::Status(403) => Self::Refused,
            ApiError::Status(503) => Self::Unavailable,
            ApiError::Transport(_) | ApiError::Decode | ApiError::TooLarge => Self::Unconfirmed,
            _ => Self::Other,
        }
    }

    /// The text shown. The form keeps what was typed in every case.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Values => "Not saved: the server refused these values.",
            Self::Refused => "Not saved: the server refused the request. Save again.",
            Self::Unavailable => "Not saved: the server cannot save now. Try again later.",
            Self::Unconfirmed => {
                "The server's answer did not arrive, so this may not be saved. Save again."
            }
            Self::NotStored => {
                "The server's answer did not arrive, and it has other values stored. Save again."
            }
            Self::Other => "Not saved: the server reported an error. Try again.",
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "preferences_tests.rs"]
mod tests;
