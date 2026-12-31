//! Users, roles and principals (ADR 0009 sections 1 and 2).
//!
//! Plain data and validation only: hashing a password is `wardenlens-api` (#292), the storage
//! is `wardenlens-index` (#291). The hash string is held in a [`PasswordHash`] that never shows
//! its content (SEC-6).

use std::fmt;

use crate::preferences::UiPreferences;
use crate::session::SessionDigest;
use crate::text::is_invisible;
use crate::time::UnixMs;
use crate::token_store::TokenId;

/// The most bytes in a [`Username`].
pub const MAX_USERNAME_LEN: usize = 32;

/// The most users the index holds (ADR 0009 section 2.2).
pub const MAX_USERS: usize = 64;

/// The most bytes in a stored PHC string (the schema's `CHECK`, ADR 0009 section 2.4).
pub const MAX_PASSWORD_HASH_LEN: usize = 256;

/// A username was refused. Each variant names the rule that failed; none carries the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidUsername {
    /// Empty.
    Empty,
    /// More than [`MAX_USERNAME_LEN`] bytes.
    TooLong,
    /// A control or invisible character (it could forge a line in a listing).
    ForbiddenCharacter,
    /// An uppercase ASCII letter. Names are never silently lowered at creation.
    Uppercase,
    /// A visible character outside `a-z 0-9 . _ -`.
    InvalidCharacter,
    /// The first character is not `a-z` or `0-9`.
    InvalidFirstCharacter,
}

impl fmt::Display for InvalidUsername {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("username is empty"),
            Self::TooLong => write!(f, "username is longer than {MAX_USERNAME_LEN} bytes"),
            Self::ForbiddenCharacter => {
                f.write_str("username contains a control or invisible character")
            }
            Self::Uppercase => f.write_str("username contains an uppercase letter"),
            Self::InvalidCharacter => {
                f.write_str("username may only contain a-z, 0-9, '.', '_' and '-'")
            }
            Self::InvalidFirstCharacter => {
                f.write_str("username must start with a lowercase letter or a digit")
            }
        }
    }
}

impl std::error::Error for InvalidUsername {}

/// A login name: 1 to [`MAX_USERNAME_LEN`] bytes of `[a-z0-9._-]`, the first of `[a-z0-9]`
/// (ADR 0009 section 2.2).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Username(String);

impl Username {
    /// Validates `s`. Uppercase is refused, never lowered (the login route lowercases the
    /// submitted name itself before calling this).
    ///
    /// # Errors
    /// [`InvalidUsername`] naming the first rule that failed; the length is checked before any
    /// character is looked at, so a huge input costs one comparison.
    pub fn parse(s: &str) -> Result<Self, InvalidUsername> {
        if s.is_empty() {
            return Err(InvalidUsername::Empty);
        }
        if s.len() > MAX_USERNAME_LEN {
            return Err(InvalidUsername::TooLong);
        }
        for c in s.chars() {
            if c.is_control() || is_invisible(c) {
                return Err(InvalidUsername::ForbiddenCharacter);
            }
            if c.is_ascii_uppercase() {
                return Err(InvalidUsername::Uppercase);
            }
            if !matches!(c, 'a'..='z' | '0'..='9' | '.' | '_' | '-') {
                return Err(InvalidUsername::InvalidCharacter);
            }
        }
        if !s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit()) {
            return Err(InvalidUsername::InvalidFirstCharacter);
        }
        Ok(Self(s.to_owned()))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Username {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A stored role code is not 1 or 2. It is a typed error, never a default (ADR 0009 section 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownRole(pub i64);

impl fmt::Display for UnknownRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown role code {}", self.0)
    }
}

impl std::error::Error for UnknownRole {}

/// The text is not the name of a role. It does not carry the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidRole;

impl fmt::Display for InvalidRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("role must be viewer or admin")
    }
}

impl std::error::Error for InvalidRole {}

/// What a user or a token may do. `Admin` can do everything `Viewer` can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// Reads cameras, recordings, storage, events and live video; its own preferences.
    Viewer,
    /// Everything a viewer can, and changes cameras and vendor accounts.
    Admin,
}

impl Role {
    /// The stored code: `viewer` is 1, `admin` is 2 (`CHECK (role IN (1, 2))`).
    #[must_use]
    pub const fn code(self) -> i64 {
        match self {
            Self::Viewer => 1,
            Self::Admin => 2,
        }
    }

    /// Every role, the one with the fewest rights first.
    pub const ALL: [Self; 2] = [Self::Viewer, Self::Admin];

    /// The role of a name ([`Self::as_str`]), as the command line and a request body give it.
    ///
    /// # Errors
    /// [`InvalidRole`] for any other text, also one that differs only in case.
    pub fn parse(s: &str) -> Result<Self, InvalidRole> {
        Self::ALL
            .into_iter()
            .find(|role| role.as_str() == s)
            .ok_or(InvalidRole)
    }

    /// The role of a stored code.
    ///
    /// # Errors
    /// [`UnknownRole`] for any code but 1 and 2.
    pub const fn from_code(code: i64) -> Result<Self, UnknownRole> {
        match code {
            1 => Ok(Self::Viewer),
            2 => Ok(Self::Admin),
            other => Err(UnknownRole(other)),
        }
    }

    /// Whether this role may do what `required` needs (`Admin` includes `Viewer`).
    #[must_use]
    pub fn allows(self, required: Self) -> bool {
        self >= required
    }

    /// The CLI and listing name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Admin => "admin",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The index row id of a user (`AUTOINCREMENT`, so always positive and never reused).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserId(i64);

impl UserId {
    /// An id, or `None` when `n` is not positive.
    #[must_use]
    pub const fn new(n: i64) -> Option<Self> {
        if n > 0 { Some(Self(n)) } else { None }
    }

    /// The row id.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The fewest bytes of a new password (ADR 0009 section 2.3).
pub const MIN_PASSWORD_LEN: usize = 12;

/// The most bytes of a new password (ADR 0009 section 2.3); the login route checks no more.
pub const MAX_PASSWORD_LEN: usize = 256;

/// A new password was refused. Each variant names the rule; none carries the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidPassword {
    /// Fewer than [`MIN_PASSWORD_LEN`] bytes.
    TooShort,
    /// More than [`MAX_PASSWORD_LEN`] bytes.
    TooLong,
    /// Holds a NUL byte.
    ContainsNul,
    /// Equal to the username.
    EqualsUsername,
}

impl fmt::Display for InvalidPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "password is shorter than {MIN_PASSWORD_LEN} bytes"),
            Self::TooLong => write!(f, "password is longer than {MAX_PASSWORD_LEN} bytes"),
            Self::ContainsNul => f.write_str("password contains a NUL byte"),
            Self::EqualsUsername => f.write_str("password is the same as the username"),
        }
    }
}

impl std::error::Error for InvalidPassword {}

/// The rules for a new password (ADR 0009 section 2.3): 12 to 256 bytes of UTF-8, no NUL, not
/// equal to the username. There are no composition rules. Checked when a password is set, never
/// at login.
///
/// # Errors
/// [`InvalidPassword`] naming the first rule that failed; the length is checked first, so a
/// huge input costs one comparison.
pub fn check_password(name: &Username, password: &str) -> Result<(), InvalidPassword> {
    if password.len() > MAX_PASSWORD_LEN {
        return Err(InvalidPassword::TooLong);
    }
    if password.len() < MIN_PASSWORD_LEN {
        return Err(InvalidPassword::TooShort);
    }
    if password.contains('\0') {
        return Err(InvalidPassword::ContainsNul);
    }
    if password == name.as_str() {
        return Err(InvalidPassword::EqualsUsername);
    }
    Ok(())
}

/// A stored PHC string was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidPasswordHash {
    /// Empty.
    Empty,
    /// More than [`MAX_PASSWORD_HASH_LEN`] bytes.
    TooLong,
    /// Does not start with `$`, or holds a character outside printable ASCII.
    NotPhc,
}

impl fmt::Display for InvalidPasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("password hash is empty"),
            Self::TooLong => write!(
                f,
                "password hash is longer than {MAX_PASSWORD_HASH_LEN} bytes"
            ),
            Self::NotPhc => f.write_str("password hash is not a PHC string"),
        }
    }
}

impl std::error::Error for InvalidPasswordHash {}

/// An opaque PHC string (`$argon2id$v=19$...`). Core only checks its shape (1 to 256 printable
/// ASCII bytes starting with `$`); parsing and verifying it is `wardenlens-api` (#292). Neither
/// `Debug` nor `Display` shows the content (SEC-6); the one way out is [`Self::expose`].
#[derive(Clone)]
pub struct PasswordHash(String);

impl PasswordHash {
    /// Validates the shape of `s`.
    ///
    /// # Errors
    /// [`InvalidPasswordHash`] naming the rule that failed. The error never carries the text.
    pub fn new(s: &str) -> Result<Self, InvalidPasswordHash> {
        if s.is_empty() {
            return Err(InvalidPasswordHash::Empty);
        }
        if s.len() > MAX_PASSWORD_HASH_LEN {
            return Err(InvalidPasswordHash::TooLong);
        }
        if !s.starts_with('$') || !s.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(InvalidPasswordHash::NotPhc);
        }
        Ok(Self(s.to_owned()))
    }

    /// The PHC string, for the hashing adapter and the store only.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PasswordHash(<redacted>)")
    }
}

impl fmt::Display for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// One row of the `users` table.
#[derive(Debug, Clone)]
pub struct UserRecord {
    /// The row id.
    pub id: UserId,
    /// The login name.
    pub name: Username,
    /// The role.
    pub role: Role,
    /// The PHC string.
    pub password_hash: PasswordHash,
    /// Whether the account is disabled (it cannot log in; its sessions are gone).
    pub disabled: bool,
    /// When the row was created.
    pub created_at: UnixMs,
    /// When the password last changed. A rehash does not change it (ADR 0009 section 5.2).
    pub password_changed_at: UnixMs,
    /// Whether the user must choose another password at the next login: the present one was
    /// generated for them (ADR 0020 section 4).
    pub must_change_password: bool,
    /// The user's UI preferences.
    pub preferences: UiPreferences,
}

/// Who a request acts as (ADR 0009 section 1).
#[derive(Debug, Clone)]
pub enum Principal {
    /// A browser session.
    Session {
        /// The user.
        user_id: UserId,
        /// The user's role at the time of the check.
        role: Role,
        /// The digest of the session id (never the id).
        session: SessionDigest,
    },
    /// An API token.
    Token {
        /// The public token id.
        token_id: TokenId,
        /// The token's role.
        role: Role,
    },
}

/// The key of the per-principal caps (ADR 0007 section 9, ADR 0008 section 7): the token id for
/// a token and the user id for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrincipalKey {
    /// A session's user.
    User(UserId),
    /// A token.
    Token(TokenId),
}

impl Principal {
    /// The role.
    #[must_use]
    pub fn role(&self) -> Role {
        match self {
            Self::Session { role, .. } | Self::Token { role, .. } => *role,
        }
    }

    /// The principal key.
    #[must_use]
    pub fn key(&self) -> PrincipalKey {
        match self {
            Self::Session { user_id, .. } => PrincipalKey::User(*user_id),
            Self::Token { token_id, .. } => PrincipalKey::Token(*token_id),
        }
    }
}

#[cfg(test)]
mod tests;
