//! Sessions (ADR 0009 section 3): the id, the digest the store keeps, and the expiry rule.
//!
//! Core holds data and the pure expiry decision. Generating the id (`getrandom`) and hashing it
//! (SHA-256) are adapter work (#292, #293): core takes no dependency for either.

use std::fmt;

use crate::time::{DurationMs, UnixMs, WallClockError};
use crate::user::UserId;

/// Bytes of entropy in a session id.
pub const SESSION_ID_BYTES: usize = 32;

/// Characters of a session id: 32 bytes as unpadded base64url.
pub const SESSION_ID_CHARS: usize = 43;

/// The most sessions one user has; a ninth login deletes the least recently used one.
pub const MAX_SESSIONS_PER_USER: usize = 8;

/// The most sessions in total: [`MAX_USERS`](crate::user::MAX_USERS) times
/// [`MAX_SESSIONS_PER_USER`] (a test pins it), so this cap never ends somebody else's session.
pub const MAX_SESSIONS: usize = 512;

/// The longest session limit, idle and absolute (400 days), and the longest cookie `Max-Age`:
/// browsers cut a longer one (ADR 0020 section 1).
pub const MAX_SESSION_LIMIT_SECS: u64 = 34_560_000;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// A cookie value was not a session id. The error carries nothing of the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidSessionId {
    /// Not exactly [`SESSION_ID_CHARS`] bytes.
    WrongLength,
    /// A character outside the base64url alphabet (padding included).
    NotBase64Url,
    /// The unused trailing bits of the last character are not zero, so two strings would name
    /// one id.
    NonCanonical,
}

impl fmt::Display for InvalidSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongLength => write!(f, "session id must be {SESSION_ID_CHARS} characters"),
            Self::NotBase64Url => f.write_str("session id must be unpadded base64url"),
            Self::NonCanonical => f.write_str("session id has non-zero trailing bits"),
        }
    }
}

impl std::error::Error for InvalidSessionId {}

/// A session id: 32 random bytes, the cookie value. A secret: `Debug` shows nothing of it and
/// there is no `Display`. The store only ever sees its [`SessionDigest`]. No `PartialEq` (SEC-7):
/// compare with [`Self::ct_eq`].
#[derive(Clone)]
pub struct SessionId([u8; SESSION_ID_BYTES]);

impl SessionId {
    /// An id from random bytes; cannot fail.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; SESSION_ID_BYTES]) -> Self {
        Self(bytes)
    }

    /// Parses a cookie value: exactly 43 characters of the base64url alphabet whose last
    /// character has zero trailing bits. Checked before any lookup (ADR 0009 section 3.3).
    ///
    /// # Errors
    /// [`InvalidSessionId`] naming the rule that failed.
    pub fn parse(s: &str) -> Result<Self, InvalidSessionId> {
        if s.len() != SESSION_ID_CHARS {
            return Err(InvalidSessionId::WrongLength);
        }
        let mut out = [0u8; SESSION_ID_BYTES];
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        let mut at = 0usize;
        for b in s.bytes() {
            let v = ALPHABET
                .iter()
                .position(|a| *a == b)
                .and_then(|p| u32::try_from(p).ok())
                .ok_or(InvalidSessionId::NotBase64Url)?;
            acc = (acc << 6) | v;
            bits = bits.saturating_add(6);
            if bits >= 8 {
                bits = bits.saturating_sub(8);
                let byte = u8::try_from((acc >> bits) & 0xff).unwrap_or(0);
                if let Some(slot) = out.get_mut(at) {
                    *slot = byte;
                    at = at.saturating_add(1);
                }
                acc &= 1u32.wrapping_shl(bits).wrapping_sub(1);
            }
        }
        // 43 characters carry 258 bits; the last 2 are padding and must be zero.
        if acc != 0 {
            return Err(InvalidSessionId::NonCanonical);
        }
        Ok(Self(out))
    }

    /// Constant-time equality (no early exit on the first differing byte). An adapter holding a
    /// stored value of the same kind should use this or `subtle`, never a short-circuit compare.
    #[must_use]
    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_32(&self.0, &other.0)
    }

    /// The id's bytes, for hashing.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; SESSION_ID_BYTES] {
        &self.0
    }

    /// The cookie value. Deliberately named: this is the secret leaving the type.
    #[must_use]
    pub fn expose_cookie_value(&self) -> String {
        let mut out = String::with_capacity(SESSION_ID_CHARS);
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for byte in self.0 {
            acc = (acc << 8) | u32::from(byte);
            bits = bits.saturating_add(8);
            while bits >= 6 {
                bits = bits.saturating_sub(6);
                out.push(char::from(sextet(acc >> bits)));
            }
            acc &= 1u32.wrapping_shl(bits).wrapping_sub(1);
        }
        if bits > 0 {
            out.push(char::from(sextet(acc << 6u32.saturating_sub(bits))));
        }
        out
    }
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    // Keeps the optimiser from turning the fold back into an early-exit compare.
    std::hint::black_box(diff) == 0
}

fn sextet(v: u32) -> u8 {
    let i = usize::try_from(v & 63).unwrap_or(0);
    ALPHABET.get(i).copied().unwrap_or(b'A')
}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionId(<redacted>)")
    }
}

/// `sha256(session id bytes)`: all the store keeps. Not the credential, but a secret in logs
/// (SEC-6): `Debug` redacts it and there is no `Display`. No `PartialEq` or `Hash` (SEC-7):
/// compare with [`Self::ct_eq`]; an adapter that needs a map key uses [`Self::as_bytes`].
#[derive(Clone)]
pub struct SessionDigest([u8; 32]);

impl SessionDigest {
    /// A digest from its 32 bytes (computed by the adapter).
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Constant-time equality (no early exit on the first differing byte).
    #[must_use]
    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_32(&self.0, &other.0)
    }

    /// The bytes, for the store.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SessionDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionDigest(<redacted>)")
    }
}

/// Idle and absolute session limits were out of range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidSessionLimits {
    /// Idle outside 600 to [`MAX_SESSION_LIMIT_SECS`] seconds.
    IdleOutOfRange,
    /// Absolute neither 0 nor within 3600 to [`MAX_SESSION_LIMIT_SECS`] seconds.
    AbsoluteOutOfRange,
    /// Idle longer than a non-zero absolute.
    IdleExceedsAbsolute,
}

impl fmt::Display for InvalidSessionLimits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdleOutOfRange => write!(
                f,
                "session idle limit must be 600 to {MAX_SESSION_LIMIT_SECS} seconds"
            ),
            Self::AbsoluteOutOfRange => write!(
                f,
                "session absolute limit must be 0 or 3600 to {MAX_SESSION_LIMIT_SECS} seconds"
            ),
            Self::IdleExceedsAbsolute => {
                f.write_str("session idle limit must not exceed the absolute limit")
            }
        }
    }
}

impl std::error::Error for InvalidSessionLimits {}

/// The session lifetime limits (`auth.session_idle_secs`, `auth.session_absolute_secs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    idle: DurationMs,
    absolute: Option<DurationMs>,
}

impl SessionLimits {
    /// The defaults: idle 400 days, no absolute limit.
    pub const DEFAULT: Self = Self {
        idle: DurationMs::from_secs(MAX_SESSION_LIMIT_SECS),
        absolute: None,
    };

    /// Validates both limits in seconds; an `absolute_secs` of 0 is "no absolute limit".
    ///
    /// # Errors
    /// [`InvalidSessionLimits`] for a value outside its range, or idle above absolute.
    pub fn new(idle_secs: u64, absolute_secs: u64) -> Result<Self, InvalidSessionLimits> {
        if !(600..=MAX_SESSION_LIMIT_SECS).contains(&idle_secs) {
            return Err(InvalidSessionLimits::IdleOutOfRange);
        }
        let idle = DurationMs::from_secs(idle_secs);
        if absolute_secs == 0 {
            return Ok(Self {
                idle,
                absolute: None,
            });
        }
        if !(3600..=MAX_SESSION_LIMIT_SECS).contains(&absolute_secs) {
            return Err(InvalidSessionLimits::AbsoluteOutOfRange);
        }
        if idle_secs > absolute_secs {
            return Err(InvalidSessionLimits::IdleExceedsAbsolute);
        }
        Ok(Self {
            idle,
            absolute: Some(DurationMs::from_secs(absolute_secs)),
        })
    }

    /// The idle limit.
    #[must_use]
    pub const fn idle(&self) -> DurationMs {
        self.idle
    }

    /// The absolute limit; `None` when a session has none.
    #[must_use]
    pub const fn absolute(&self) -> Option<DurationMs> {
        self.absolute
    }

    /// When a session made at `created_at` ends whatever happens, in Unix milliseconds; `None`
    /// without an absolute limit.
    #[must_use]
    pub fn absolute_end_ms(&self, created_at: UnixMs) -> Option<i64> {
        self.absolute.map(|limit| plus(created_at, limit))
    }

    /// When a session ends unless it is used again: `min(last_seen + idle, created_at +
    /// absolute)` (ADR 0020 section 1).
    fn end(&self, created_at: UnixMs, last_seen: UnixMs) -> Result<UnixMs, WallClockError> {
        let idle = plus(last_seen, self.idle);
        let end = self
            .absolute_end_ms(created_at)
            .map_or(idle, |absolute| absolute.min(idle));
        UnixMs::new(end)
    }
}

fn plus(at: UnixMs, d: DurationMs) -> i64 {
    let ms = i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    at.as_i64().saturating_add(ms)
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// One use of a session, as the store writes it: both columns move together, only forward, and
/// only while the session still exists and has not ended (ADR 0020 section 1).
#[derive(Debug, Clone)]
pub struct SessionUse {
    /// The session.
    pub digest: SessionDigest,
    /// When it was used: the new `last_seen`.
    pub at: UnixMs,
    /// When it now ends unless it is used again: the new `expires_at`.
    pub ends_at: UnixMs,
}

/// One row of the `sessions` table.
#[derive(Debug, Clone)]
pub struct SessionRecord {
    /// `sha256` of the session id.
    pub digest: SessionDigest,
    /// The owner.
    pub user_id: UserId,
    /// When it was created.
    pub created_at: UnixMs,
    /// When a request last used it (persisted at most once a minute, so it can lag).
    pub last_seen: UnixMs,
    /// When it ends unless it is used before. The only thing that decides it: a start of the
    /// service lowers it to what the configured limits allow.
    pub expires_at: UnixMs,
}

impl SessionRecord {
    /// A session created at `now` and last seen then.
    ///
    /// # Errors
    /// [`WallClockError`] when its end is past the supported range (year 2099).
    pub fn start(
        digest: SessionDigest,
        user_id: UserId,
        now: UnixMs,
        limits: &SessionLimits,
    ) -> Result<Self, WallClockError> {
        Ok(Self {
            digest,
            user_id,
            created_at: now,
            last_seen: now,
            expires_at: limits.end(now, now)?,
        })
    }

    /// Whether the session is over, at the exact millisecond: `now` equal to the end is ended.
    #[must_use]
    pub fn has_ended(&self, now: UnixMs) -> bool {
        now >= self.expires_at
    }

    /// The use of this session at `now`.
    ///
    /// # Errors
    /// [`WallClockError`] when the new end is past the supported range (year 2099).
    pub fn used_at(
        &self,
        now: UnixMs,
        limits: &SessionLimits,
    ) -> Result<SessionUse, WallClockError> {
        Ok(SessionUse {
            digest: self.digest.clone(),
            at: now,
            ends_at: limits.end(self.created_at, now)?,
        })
    }

    /// Applies `usage` by the store's own rule: only forward, and never to an ended session.
    pub fn touch(&mut self, usage: &SessionUse) {
        if usage.at > self.last_seen && !self.has_ended(usage.at) {
            self.last_seen = usage.at;
            self.expires_at = usage.ends_at;
        }
    }
}

/// What a login's session insert did (ADR 0009 section 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    /// The row was inserted (eviction and revoke done in the same transaction).
    Inserted,
    /// Zero rows: the password changed, the user was disabled or deleted since the verify.
    /// Nothing was evicted or revoked. The login is a `401`.
    UserChanged,
}

/// A login's session insert, conditioned on the user still being the one that was verified.
#[derive(Debug, Clone)]
pub struct LoginInsert {
    /// The session to insert.
    pub session: SessionRecord,
    /// The `password_changed_at` read from the snapshot; the insert happens only while the row
    /// still holds it and the user is not disabled.
    pub expected_password_changed_at: UnixMs,
    /// The single valid session cookie presented with the login, to revoke in the same
    /// transaction; `None` when there was none or the cookies were duplicated.
    pub revoke: Option<SessionDigest>,
}

#[cfg(test)]
mod tests;
