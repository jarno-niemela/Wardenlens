//! Ports for users and sessions: plain data access, no hashing and no comparing of secrets
//! (ADR 0004, ADR 0009 section 2.7). `wardenlens-index` implements them (#291); the API (#292,
//! #293) and the CLI (#294) call them.

use std::fmt;
use std::future::Future;

use crate::preferences::UiPreferences;
use crate::session::{InsertOutcome, LoginInsert, SessionDigest, SessionRecord, SessionUse};
use crate::time::UnixMs;
use crate::user::{MAX_USERS, PasswordHash, Role, UserId, UserRecord, Username};
use crate::user_change::{
    Actor, OwnPassword, PasswordOrigin, UserChange, UserChangeError, UserChangeOutcome, UserRef,
};

/// A stored row could not be turned into a value. The row is not used and no default is
/// substituted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorruptRow {
    /// A role code that is not 1 or 2.
    UnknownRole(i64),
    /// A stored name that does not parse as a [`Username`].
    InvalidUsername,
    /// A stored hash that is not shaped like a PHC string.
    InvalidPasswordHash,
    /// Stored preferences that do not parse or are out of range.
    InvalidPreferences,
    /// A non-positive user id, a digest that is not 32 bytes or a time out of range.
    InvalidField,
}

impl fmt::Display for CorruptRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownRole(code) => write!(f, "unknown role code {code}"),
            Self::InvalidUsername => f.write_str("stored username is invalid"),
            Self::InvalidPasswordHash => f.write_str("stored password hash is malformed"),
            Self::InvalidPreferences => f.write_str("stored preferences are invalid"),
            Self::InvalidField => f.write_str("stored id, digest or time is out of range"),
        }
    }
}

/// Why a user or session store call failed. Each variant names the cause that was observed
/// (ERR-6); none carries a name, a hash or a digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStoreError {
    /// The database stayed locked past the busy timeout, or the timed lock of ADR 0009 section
    /// 5.2 ran out.
    Busy,
    /// The backing store failed (I/O, schema or constraint).
    Unavailable,
    /// A stored row is not valid.
    Corrupt(CorruptRow),
}

impl fmt::Display for AuthStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("auth store busy"),
            Self::Unavailable => f.write_str("auth store unavailable"),
            Self::Corrupt(row) => write!(f, "auth store row corrupt: {row}"),
        }
    }
}

impl std::error::Error for AuthStoreError {}

/// Why [`UserAdmin::add`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddUserError {
    /// The session is over, its user is disabled or no admin any more, or the actor is a token;
    /// nothing was written.
    ActorRefused,
    /// A user with this name exists; nothing was written.
    NameTaken,
    /// The store holds [`MAX_USERS`] users; nothing was written.
    Full,
    /// The store failed.
    Store(AuthStoreError),
}

impl fmt::Display for AddUserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ActorRefused => f.write_str("the caller may not add users (any more)"),
            Self::NameTaken => f.write_str("a user with this name already exists"),
            Self::Full => write!(f, "the store holds {MAX_USERS} users"),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for AddUserError {}

/// What a rehash or a change of the preferences found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOutcome {
    /// The user existed and was changed.
    Changed,
    /// No such user; nothing changed.
    NotFound,
}

/// A user to create. The password is already hashed.
#[derive(Debug, Clone)]
pub struct NewUser {
    /// The login name.
    pub name: Username,
    /// The role.
    pub role: Role,
    /// The PHC string.
    pub password_hash: PasswordHash,
    /// Whether the user has to change the password at the first login.
    pub password_origin: PasswordOrigin,
    /// Creation time (also the first `password_changed_at`).
    pub now: UnixMs,
}

/// Runtime access to users: what the authentication snapshot and the preferences routes need.
pub trait UserStore {
    /// Every user, oldest id first (at most [`MAX_USERS`]); the snapshot reads this.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails or a row is corrupt.
    fn list(&self) -> impl Future<Output = Result<Vec<UserRecord>, AuthStoreError>> + Send;

    /// [`list`](Self::list) for a caller who **has already authenticated** (the list of users of an
    /// admin). The default is `list`; an adapter that limits lookups by who asks **must** override
    /// it, or a flood of logins takes the places of the admin.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails or a row is corrupt.
    fn list_authenticated(
        &self,
    ) -> impl Future<Output = Result<Vec<UserRecord>, AuthStoreError>> + Send {
        self.list()
    }

    /// One user by id; `Ok(None)` when absent.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails or the row is corrupt.
    fn find(
        &self,
        id: UserId,
    ) -> impl Future<Output = Result<Option<UserRecord>, AuthStoreError>> + Send;

    /// Replaces the own preferences of the user `id`. Changes neither the role, nor the password
    /// timestamp, nor `disabled`. [`ChangeOutcome::NotFound`] also means that `session` is over at
    /// `now` or is not one of this user, or that the user is disabled.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails.
    fn set_preferences(
        &self,
        session: &SessionDigest,
        id: UserId,
        preferences: &UiPreferences,
        now: UnixMs,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send;
}

/// User management, by an admin's session or on the host (ADR 0020 section 4). The store checks the
/// actor, the last active admin and the change itself in one write transaction.
pub trait UserAdmin {
    /// Creates a user.
    ///
    /// # Errors
    /// [`AddUserError::ActorRefused`], [`AddUserError::NameTaken`], [`AddUserError::Full`],
    /// [`AddUserError::Store`].
    fn add(
        &self,
        actor: &Actor,
        user: &NewUser,
    ) -> impl Future<Output = Result<UserId, AddUserError>> + Send;

    /// Changes `user`, and ends their logins as [`UserChange`] says.
    ///
    /// # Errors
    /// [`UserChangeError`]; nothing was written.
    fn change(
        &self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> impl Future<Output = Result<UserChangeOutcome, UserChangeError>> + Send;

    /// Sets the own password of the user of `session` and starts their new session.
    /// [`InsertOutcome::UserChanged`]: the session is over, its user is disabled or another one, or
    /// the password was changed since [`OwnPassword::expected_password_changed_at`] was read;
    /// nothing was written.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails.
    fn change_own_password(
        &self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> impl Future<Output = Result<InsertOutcome, AuthStoreError>> + Send;

    /// Replaces the hash with a re-computation of the same password (a rehash after a parameter
    /// change, ADR 0009 sections 2.4 and 5.2), only while the stored hash is still `old`. It has no
    /// actor: the login that just verified the password does it.
    /// Leaves `password_changed_at` and every session untouched, so a login's own guarded
    /// session insert (and every other device's session) still stands. `Changed` means the row
    /// was rewritten; `NotFound` means nothing matched (no such user, or the stored hash is no
    /// longer `old`, for instance because a second device rehashed first or `passwd` ran).
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails.
    fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send;
}

/// Session storage. The store keeps the digest only; it never hashes or compares a secret.
pub trait SessionStore {
    /// Looks a session up by digest; `Ok(None)` when absent.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails or the row is corrupt.
    fn find(
        &self,
        digest: &SessionDigest,
    ) -> impl Future<Output = Result<Option<SessionRecord>, AuthStoreError>> + Send;

    /// [`find`](Self::find) for a session that has **already authenticated** and is only looked
    /// up again (the event socket's 30 s re-validation, ADR 0007 section 9): an adapter that
    /// limits lookups by who asks gives it the authenticated share. The default is `find`; an adapter
    /// that limits lookups by caller **must** override it, or a re-validation takes the pre-auth
    /// share.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails or the row is corrupt.
    fn find_authenticated(
        &self,
        digest: &SessionDigest,
    ) -> impl Future<Output = Result<Option<SessionRecord>, AuthStoreError>> + Send {
        self.find(digest)
    }

    /// Inserts the login's session in one transaction conditioned on the user still being the
    /// one verified: `password_changed_at` unchanged and not disabled. Together, and only when
    /// a row was inserted: `prune_expired(now)`, the revoke of the presented
    /// session and then the eviction of the least recently used session past
    /// [`MAX_SESSIONS_PER_USER`](crate::session::MAX_SESSIONS_PER_USER) and past
    /// [`MAX_SESSIONS`](crate::session::MAX_SESSIONS), never of the new one. Zero rows is [`InsertOutcome::UserChanged`], not an error.
    ///
    /// # Errors
    /// [`AuthStoreError`] for any store failure (the login is then a `503`, never a counted
    /// failure).
    fn insert_for_login(
        &self,
        login: &LoginInsert,
        now: UnixMs,
    ) -> impl Future<Output = Result<InsertOutcome, AuthStoreError>> + Send;

    /// Deletes one session (logout); `true` when it existed.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails.
    fn delete(
        &self,
        digest: &SessionDigest,
    ) -> impl Future<Output = Result<bool, AuthStoreError>> + Send;

    /// Persists each use: the last use and the new end together, only for a session that was last
    /// used before it and has not ended by then. A session that no longer exists is skipped,
    /// never recreated, so a use cannot undo a logout.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails.
    fn flush_last_seen(
        &self,
        seen: &[SessionUse],
    ) -> impl Future<Output = Result<(), AuthStoreError>> + Send;

    /// How many sessions have not ended at `now`, for each user who has any.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails or a row is corrupt.
    fn count_active(
        &self,
        now: UnixMs,
    ) -> impl Future<Output = Result<Vec<(UserId, u32)>, AuthStoreError>> + Send;

    /// Deletes every session that has ended at `now`; returns how many.
    ///
    /// # Errors
    /// [`AuthStoreError`] when the store fails.
    fn prune_expired(
        &self,
        now: UnixMs,
    ) -> impl Future<Output = Result<u64, AuthStoreError>> + Send;
}

#[cfg(test)]
mod tests;
