//! A change to a user and who makes it (ADR 0020 sections 2 and 4; ticket #923).
//!
//! Plain data for the port [`UserAdmin`](crate::auth_store::UserAdmin). The store decides inside
//! its own write transaction whether the actor may still make the change, so nothing that happened
//! between the check of a request and its write (a logout, a demotion, a new password) is missed.

use std::fmt;

use crate::auth_store::AuthStoreError;
use crate::session::{SessionDigest, SessionRecord};
use crate::time::UnixMs;
use crate::token_store::TokenId;
use crate::user::{PasswordHash, Role, UserId, Username};

/// Who asks for a change to a user.
#[derive(Debug, Clone)]
pub enum Actor {
    /// The session of an admin. The store checks again that it is alive and that its user is
    /// active and still an admin.
    Session(SessionDigest),
    /// An API token. It may change no user, whatever its role (ADR 0009 section 2.6).
    Token(TokenId),
    /// A person on the host, who may do everything.
    CommandLine(LastAdmin),
}

/// What happens to a change that takes away the last active admin. Only the command line can
/// choose; a session always keeps the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastAdmin {
    /// It is refused.
    Keep,
    /// It is made (`--force`).
    MayGo,
}

/// The user to change. A route has the id, the command line the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserRef {
    /// By row id, which never stands for another user later.
    Id(UserId),
    /// By login name.
    Name(Username),
}

/// Where a password comes from. It decides whether the user has to change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordOrigin {
    /// Chosen by a person: it stays, and "must change" is cleared.
    Chosen,
    /// Generated for somebody else: the user must change it at the next login.
    Generated,
}

impl PasswordOrigin {
    /// Whether the user has to choose another password.
    #[must_use]
    pub const fn must_change(self) -> bool {
        matches!(self, Self::Generated)
    }
}

/// A change to an existing user. All but [`Enable`](Self::Enable) and the same role again end every
/// login of the user (ADR 0020 section 2).
#[derive(Debug, Clone)]
pub enum UserChange {
    /// Another role.
    Role(Role),
    /// The user can log in again.
    Enable,
    /// The user cannot log in any more.
    Disable,
    /// The user is gone. Ids are never reused.
    Delete,
    /// A new password, already hashed. `password_changed_at` becomes `max(now, old + 1)`
    /// (strictly greater, so a change in the same millisecond is still seen, ADR 0009 section 5.2).
    Password {
        /// The PHC string.
        hash: PasswordHash,
        /// Whether the user has to change it.
        origin: PasswordOrigin,
    },
}

/// What a [`UserChange`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserChangeOutcome {
    /// The change is made.
    Changed,
    /// The user already had this role or was enabled already. Nothing changed, no login ended.
    Same,
    /// No such user; nothing changed.
    NotFound,
}

/// Why a [`UserChange`] was refused or failed. Nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserChangeError {
    /// The session is over, its user is disabled or no admin any more, or the actor is a token.
    ActorRefused,
    /// The session would change its own user. The own password has its own way
    /// ([`OwnPassword`]).
    OwnAccount,
    /// No active admin would be left.
    LastAdmin,
    /// The store failed.
    Store(AuthStoreError),
}

impl fmt::Display for UserChangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ActorRefused => f.write_str("the caller may not change users (any more)"),
            Self::OwnAccount => f.write_str("an admin cannot change their own account this way"),
            Self::LastAdmin => f.write_str("no active admin would be left"),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for UserChangeError {}

/// A user's own new password. It clears "must change", ends every login of the user and starts a
/// new one for the page that asked, in one transaction, so a copied cookie ends too.
#[derive(Debug, Clone)]
pub struct OwnPassword {
    /// The PHC string of the new password.
    pub hash: PasswordHash,
    /// The `password_changed_at` read **before** the current password was checked. If it has moved
    /// (an admin set a new password meanwhile), nothing is written.
    pub expected_password_changed_at: UnixMs,
    /// The new session; its user is the one whose password changes. Its id must be fresh: the store
    /// refuses the digest of the old one, because a copied cookie would live on.
    pub session: SessionRecord,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_generated_password_must_be_changed() {
        assert!(PasswordOrigin::Generated.must_change());
        assert!(!PasswordOrigin::Chosen.must_change());
    }

    #[test]
    fn each_refusal_says_what_was_refused() {
        let texts = [
            (UserChangeError::ActorRefused, "may not change users"),
            (UserChangeError::OwnAccount, "own account"),
            (UserChangeError::LastAdmin, "no active admin"),
            (UserChangeError::Store(AuthStoreError::Busy), "busy"),
        ];
        for (e, want) in texts {
            assert!(e.to_string().contains(want), "{e}");
        }
    }

    #[test]
    fn an_actor_shows_no_digest() {
        let shown = format!("{:?}", Actor::Session(SessionDigest::from_bytes([7; 32])));
        assert_eq!(shown, "Session(SessionDigest(<redacted>))");
    }
}
