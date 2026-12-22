//! The pure half of the user's preferences (task #781): the limits of each field, the one copy the pages share and the form
//! that edits it.
//!
//! No browser type, so the native tests run exactly the code the pages run. [`Shared`] is the only place the application
//! keeps the saved preferences: the Live page draws from it and the Settings page edits it, so neither can overwrite the
//! other with an older copy.

use crate::api::client::ApiError;
use crate::api::types::Preferences;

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
        let digits = text.trim();
        // `u32::from_str` also takes a leading `+`.
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let (low, high) = self.range();
        digits
            .parse()
            .ok()
            .filter(|value| (low..=high).contains(value))
    }
}

/// Which saves a read of the preferences had seen when it started ([`Shared::read_started`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadTicket(u64);

/// The saved preferences as far as the application knows them, for every page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared {
    saved: Option<Preferences>,
    saving: bool,
    /// Moves when a save starts and when one succeeds.
    saves: u64,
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
    pub const fn read_started(&self) -> ReadTicket {
        ReadTicket(self.saves)
    }

    /// A read answered. It is dropped when a save has started or succeeded since the read started: the answer may be older
    /// than what was saved.
    pub fn read_answered(&mut self, ticket: ReadTicket, answer: Preferences) {
        if ticket == self.read_started() {
            self.saved = Some(answer);
        }
    }

    /// A save starts. `false`, and nothing starts, while another one is on its way: the server could finish them in either
    /// order.
    #[must_use]
    pub const fn save_started(&mut self) -> bool {
        if self.saving {
            return false;
        }
        self.saving = true;
        self.saves = self.saves.wrapping_add(1);
        true
    }

    /// The save ended: `stored` is what the server says it stored, `None` when the save failed.
    pub fn save_ended(&mut self, stored: Option<Preferences>) {
        self.saving = false;
        if let Some(stored) = stored {
            self.saves = self.saves.wrapping_add(1);
            self.saved = Some(stored);
        }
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
    /// No usable answer: the values may or may not have been saved.
    Unconfirmed,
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
            Self::Other => "Not saved: the server reported an error. Try again.",
        }
    }
}

/// How the form's latest save ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Outcome {
    /// Nothing to say: no save yet, or the form was changed after it.
    #[default]
    None,
    Saved,
    /// Saved, but the form was changed while the save was on its way.
    SavedBeforeChange,
    Failed(SaveFailure),
}

/// What the form says about saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveStatus {
    /// The value of `data-save`: `none`, `saving`, `saved` or `failed`.
    pub attribute: &'static str,
    /// The text.
    pub text: &'static str,
}

/// The preferences form: what is typed in each field, over the saved values it started from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    base: Option<Preferences>,
    texts: [String; Field::ALL.len()],
    outcome: Outcome,
}

impl Form {
    fn slot(&mut self, field: Field) -> Option<&mut String> {
        let at = Field::ALL.iter().position(|f| *f == field)?;
        self.texts.get_mut(at)
    }

    /// The text in `field`.
    #[must_use]
    pub fn text(&self, field: Field) -> &str {
        Field::ALL
            .iter()
            .zip(&self.texts)
            .find(|(f, _)| **f == field)
            .map_or("", |(_, text)| text)
    }

    /// The saved values are `saved` now. A field the user has not changed follows them; a changed one keeps its text.
    pub fn rebase(&mut self, saved: &Preferences) {
        for field in Field::ALL {
            let untouched = self
                .base
                .as_ref()
                .is_none_or(|base| self.text(field) == field.of(base).to_string());
            if untouched && let Some(slot) = self.slot(field) {
                *slot = field.of(saved).to_string();
            }
        }
        self.base = Some(saved.clone());
    }

    /// The user typed `text` in `field`.
    pub fn edit(&mut self, field: Field, text: String) {
        if let Some(slot) = self.slot(field) {
            *slot = text;
        }
        self.outcome = Outcome::None;
    }

    /// What is wrong with `field`, if anything.
    #[must_use]
    pub fn error(&self, field: Field) -> Option<String> {
        let (low, high) = field.range();
        field
            .parse(self.text(field))
            .is_none()
            .then(|| format!("Enter a whole number from {low} to {high}."))
    }

    /// The values to save; `None` while a field is wrong.
    #[must_use]
    pub fn values(&self) -> Option<Preferences> {
        let value = |field: Field| field.parse(self.text(field));
        Some(Preferences {
            grid_max: value(Field::GridMax)?,
            recap_speed: value(Field::RecapSpeed)?,
            recent_motion_minutes: value(Field::RecentMotionMinutes)?,
            tile_min_height: value(Field::TileMinHeight)?,
            tile_min_width: value(Field::TileMinWidth)?,
        })
    }

    /// The save of `sent` ended. The texts stay as they are.
    pub fn save_ended(&mut self, sent: &Preferences, result: Result<(), SaveFailure>) {
        self.outcome = match result {
            Err(failure) => Outcome::Failed(failure),
            Ok(()) if self.values().as_ref() == Some(sent) => Outcome::Saved,
            Ok(()) => Outcome::SavedBeforeChange,
        };
    }

    /// What to say about saving; `saving` is [`Shared::saving`].
    #[must_use]
    pub const fn status(&self, saving: bool) -> SaveStatus {
        let (attribute, text) = match self.outcome {
            _ if saving => ("saving", "Saving\u{2026}"),
            Outcome::None => ("none", ""),
            Outcome::Saved => ("saved", "Saved."),
            Outcome::SavedBeforeChange => (
                "saved",
                "Saved, without the changes you made since. Save again to keep them.",
            ),
            Outcome::Failed(failure) => ("failed", failure.text()),
        };
        SaveStatus { attribute, text }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "preferences_tests.rs"]
mod tests;
