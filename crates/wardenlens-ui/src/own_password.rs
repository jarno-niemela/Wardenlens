//! The own password (task #881, ADR 0020 section 4): what the form checks before it sends anything, what each answer of the
//! server means and what the page says about it. Also what besides a password lets a user in ([`Access`]), which the Users
//! page shows too.
//!
//! Pure, so the native tests cover the code the browser runs. No text here holds a password: the checks borrow the fields
//! and answer with a [`Problem`].

use crate::api::client::{ApiError, CallFailure};
use crate::api::types::AccessItem;
use crate::recent::start_text;

/// Element ids and `data-` hooks that the browser tests drive.
pub mod hooks {
    /// The page, or the view that a user with a generated password gets instead of the application. `data-state` is
    /// `loading`, `form` or `done`.
    pub const PAGE: &str = "own-password";
    /// The form.
    pub const FORM: &str = "own-password-form";
    /// The name of the user, read-only; password managers read it.
    pub const USERNAME: &str = "own-password-username";
    /// The current password.
    pub const CURRENT: &str = "own-password-current";
    /// The new password.
    pub const NEW: &str = "own-password-new";
    /// The new password again.
    pub const REPEAT: &str = "own-password-repeat";
    /// Shows and hides the three passwords; `aria-pressed` is `true` while they are shown.
    pub const REVEAL: &str = "own-password-reveal";
    /// Sends the form.
    pub const SUBMIT: &str = "own-password-submit";
    /// What is wrong (`role="alert"`), present only while something is.
    pub const ERROR: &str = "own-password-error";
    /// Says that the password was changed.
    pub const DONE: &str = "own-password-done";
}

/// The fewest bytes of a new password; the server has the same rule.
pub const MIN_LEN: usize = 12;
/// The most bytes of a new password.
pub const MAX_LEN: usize = 256;

/// A field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The current password.
    Current,
    /// The new one.
    New,
    /// The new one again.
    Repeat,
}

/// What the form finds wrong before it sends anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// No current password.
    NoCurrent,
    /// Fewer than [`MIN_LEN`] bytes.
    TooShort,
    /// More than [`MAX_LEN`] bytes.
    TooLong,
    /// Holds a character that no password may have.
    BadCharacter,
    /// The name of the user.
    IsUsername,
    /// The current password.
    IsCurrent,
    /// The two new ones differ.
    RepeatDiffers,
}

impl Problem {
    /// The field to go to.
    #[must_use]
    pub const fn field(self) -> Field {
        match self {
            Self::NoCurrent => Field::Current,
            Self::TooShort
            | Self::TooLong
            | Self::BadCharacter
            | Self::IsUsername
            | Self::IsCurrent => Field::New,
            Self::RepeatDiffers => Field::Repeat,
        }
    }

    /// What the form says.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoCurrent => "Enter your current password.",
            Self::TooShort => "The new password is too short. Use at least 12 characters.",
            Self::TooLong => "The new password is too long. Use at most 256 characters.",
            Self::BadCharacter => {
                "The new password has a character that cannot be used. Type it again."
            }
            Self::IsUsername => "The new password cannot be your username. Choose another one.",
            Self::IsCurrent => {
                "The new password is the same as the current one. Choose another one."
            }
            Self::RepeatDiffers => {
                "The two new passwords are not the same. Type the new one again."
            }
        }
    }
}

/// The rules of the server for a new password (ADR 0009 section 2.3), and that both new ones are the same.
///
/// # Errors
/// The first [`Problem`].
pub fn check(user: &str, current: &str, new: &str, repeat: &str) -> Result<(), Problem> {
    if current.is_empty() {
        return Err(Problem::NoCurrent);
    }
    if new.len() < MIN_LEN {
        return Err(Problem::TooShort);
    }
    if new.len() > MAX_LEN {
        return Err(Problem::TooLong);
    }
    if new.contains('\0') {
        return Err(Problem::BadCharacter);
    }
    if new == user {
        return Err(Problem::IsUsername);
    }
    if new == current {
        return Err(Problem::IsCurrent);
    }
    if new != repeat {
        return Err(Problem::RepeatDiffers);
    }
    Ok(())
}

/// Why a password that was asked again was not accepted, or could not be checked. The own page and the question of the Users
/// page both show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The current password is wrong.
    Wrong,
    /// Too many wrong passwords; the seconds to wait, when the server says them.
    Throttled(Option<u32>),
    /// The server refuses this address or this browser.
    Address,
    /// The page's protection was renewed; the next try works.
    Again,
    /// The server refuses the new password.
    NewRefused,
    /// The session ended: the page goes to the login, so nothing is said.
    SessionEnded,
    /// Nothing is known: the server is busy, or its answer did not arrive. The change may have been made.
    Unsure,
    /// Any other answer.
    Other,
}

impl Refusal {
    /// Reads the failure of a request that carried a password.
    #[must_use]
    pub fn of(failure: &CallFailure) -> Self {
        match (&failure.error, failure.code.as_deref()) {
            (ApiError::Unauthenticated, _) => Self::SessionEnded,
            (ApiError::Status(403), Some("verification_failed")) => Self::Wrong,
            (ApiError::Status(403), Some("csrf_failed")) => Self::Again,
            (ApiError::Status(403), Some("origin_not_allowed" | "insecure_transport")) => {
                Self::Address
            }
            (ApiError::Status(413 | 422), _) => Self::NewRefused,
            (ApiError::Status(429), _) => Self::Throttled(failure.retry_after),
            // A success whose body did not arrive or could not be read is a change that was made.
            // So is one that the server gave up waiting for (`408`): its task goes on.
            (
                ApiError::Status(408 | 500..=599)
                | ApiError::Transport(_)
                | ApiError::TooLarge
                | ApiError::Decode,
                _,
            ) => Self::Unsure,
            _ => Self::Other,
        }
    }

    /// [`Self::of`] for an error without a code.
    #[must_use]
    pub fn of_error(error: ApiError) -> Self {
        Self::of(&CallFailure {
            error,
            code: None,
            retry_after: None,
        })
    }

    /// What the page says; `None`: nothing, because the login shows.
    #[must_use]
    pub fn message(self) -> Option<String> {
        let text = match self {
            Self::Wrong => "That is not your current password. Try again.",
            Self::Throttled(secs) => return Some(wait_text(secs)),
            Self::Address => {
                "The server did not accept this address or this browser. Open Wardenlens at one of the addresses configured for it."
            }
            Self::Again => "That did not go through. Try again.",
            Self::NewRefused => "The server did not accept the new password. Choose another one.",
            Self::SessionEnded => return None,
            Self::Unsure => "The server did not answer in time. Try again in a moment.",
            Self::Other => "That did not work. Try again.",
        };
        Some(text.to_owned())
    }
}

/// What the form says after a change without an answer. Another session, or the old one, proves nothing: the change may come
/// late, and a login in another tab makes a new session too. Nor does a first password that is chosen now: another tab may
/// have chosen it.
pub const MAYBE_CHANGED: &str = "The server did not answer in time. Your password may already be changed. \
     If you have to sign in again, or the old password is refused, try the new one first.";

/// What the login says then.
pub const MAYBE_CHANGED_AT_LOGIN: &str =
    "Your password may have been changed. Try the new one first.";

/// What the form adds to a refusal while an earlier change is in doubt: the refusal says nothing about that one.
pub const MAYBE_CHANGED_BEFORE: &str = "The new password from your earlier try may already be the current one. \
     If so, sign out and sign in with it.";

/// What the form says after a refused change. `in_doubt`: an earlier one may have been made.
#[must_use]
pub fn refusal_text(refusal: Refusal, in_doubt: bool) -> Option<String> {
    let text = refusal.message()?;
    Some(match (in_doubt, refusal) {
        (false, _) => text,
        // Not "try again": the old password would be refused each time.
        (true, Refusal::Wrong) => {
            format!("That is not your current password. {MAYBE_CHANGED_BEFORE}")
        }
        (true, _) => format!("{text} {MAYBE_CHANGED_BEFORE}"),
    })
}

/// What to say after too many wrong passwords. `secs` is rounded up to minutes, so nobody comes back too early.
#[must_use]
pub fn wait_text(secs: Option<u32>) -> String {
    let when = match secs.map(|s| s.div_ceil(60).max(1)) {
        None => "in a few minutes".to_owned(),
        Some(1) => "in 1 minute".to_owned(),
        Some(n) => format!("in {n} minutes"),
    };
    format!("Too many wrong passwords. Try again {when}.")
}

/// One passkey or API key, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessLine {
    /// Its name.
    pub name: String,
    /// When it was added and last used.
    pub dates: String,
}

impl AccessLine {
    fn of(item: AccessItem) -> Self {
        let used = item.last_used_at_ms.map_or_else(
            || "never used".to_owned(),
            |at| format!("last used {}", start_text(at)),
        );
        Self {
            dates: format!("Added {}, {used}", start_text(item.created_at_ms)),
            name: item.name,
        }
    }
}

/// What besides the password lets a user in. Two of the same name are two lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// The passkeys.
    pub passkeys: Vec<AccessLine>,
    /// The API keys.
    pub keys: Vec<AccessLine>,
}

impl Access {
    /// The lists of the server, in words.
    #[must_use]
    pub fn new(passkeys: Vec<AccessItem>, keys: Vec<AccessItem>) -> Self {
        let lines = |items: Vec<AccessItem>| items.into_iter().map(AccessLine::of).collect();
        Self {
            passkeys: lines(passkeys),
            keys: lines(keys),
        }
    }

    /// Nothing to show or to ask.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.passkeys.is_empty() && self.keys.is_empty()
    }
}

#[cfg(test)]
#[path = "own_password_tests.rs"]
mod tests;
