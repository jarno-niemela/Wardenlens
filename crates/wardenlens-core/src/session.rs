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

/// The most sessions one user has; the oldest is deleted when a ninth is created.
pub const MAX_SESSIONS_PER_USER: usize = 8;

/// The most sessions in total.
pub const MAX_SESSIONS: usize = 512;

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
    /// Idle outside 600 to 604800 seconds.
    IdleOutOfRange,
    /// Absolute outside 3600 to 2592000 seconds.
    AbsoluteOutOfRange,
    /// Idle longer than absolute.
    IdleExceedsAbsolute,
}

impl fmt::Display for InvalidSessionLimits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdleOutOfRange => f.write_str("session idle limit must be 600 to 604800 seconds"),
            Self::AbsoluteOutOfRange => {
                f.write_str("session absolute limit must be 3600 to 2592000 seconds")
            }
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
    absolute: DurationMs,
}

impl SessionLimits {
    /// The defaults: idle 12 h, absolute 7 days.
    pub const DEFAULT: Self = Self {
        idle: DurationMs::from_secs(43_200),
        absolute: DurationMs::from_secs(604_800),
    };

    /// Validates both limits in seconds.
    ///
    /// # Errors
    /// [`InvalidSessionLimits`] for a value outside its range, or idle above absolute.
    pub fn new(idle_secs: u64, absolute_secs: u64) -> Result<Self, InvalidSessionLimits> {
        if !(600..=604_800).contains(&idle_secs) {
            return Err(InvalidSessionLimits::IdleOutOfRange);
        }
        if !(3600..=2_592_000).contains(&absolute_secs) {
            return Err(InvalidSessionLimits::AbsoluteOutOfRange);
        }
        if idle_secs > absolute_secs {
            return Err(InvalidSessionLimits::IdleExceedsAbsolute);
        }
        Ok(Self {
            idle: DurationMs::from_secs(idle_secs),
            absolute: DurationMs::from_secs(absolute_secs),
        })
    }

    /// The idle limit.
    #[must_use]
    pub const fn idle(&self) -> DurationMs {
        self.idle
    }

    /// The absolute limit.
    #[must_use]
    pub const fn absolute(&self) -> DurationMs {
        self.absolute
    }
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Why a session is over, or that it is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Neither limit has been reached.
    Active,
    /// `now >= last_seen + idle`.
    IdleExpired,
    /// `now >= expires_at`. Wins when both hold.
    AbsoluteExpired,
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
    /// The absolute expiry: `created_at` plus the absolute limit.
    pub expires_at: UnixMs,
}

impl SessionRecord {
    /// A session created at `now`, last seen then, expiring at `now` plus the absolute limit.
    ///
    /// # Errors
    /// [`WallClockError`] when that instant is past the supported range (year 2099).
    pub fn start(
        digest: SessionDigest,
        user_id: UserId,
        now: UnixMs,
        limits: &SessionLimits,
    ) -> Result<Self, WallClockError> {
        let abs = i64::try_from(limits.absolute.as_millis()).unwrap_or(i64::MAX);
        Ok(Self {
            digest,
            user_id,
            created_at: now,
            last_seen: now,
            expires_at: UnixMs::new(now.as_i64().saturating_add(abs))?,
        })
    }

    /// Whichever limit comes first ends the session, at the exact millisecond: `now` equal to
    /// the limit is expired (ADR 0009 section 3.4).
    #[must_use]
    pub fn state(&self, now: UnixMs, limits: &SessionLimits) -> SessionState {
        if now >= self.expires_at {
            return SessionState::AbsoluteExpired;
        }
        let idle = i64::try_from(limits.idle.as_millis()).unwrap_or(i64::MAX);
        if now.as_i64() >= self.last_seen.as_i64().saturating_add(idle) {
            return SessionState::IdleExpired;
        }
        SessionState::Active
    }

    /// Records a use at `now`; `last_seen` only moves forward.
    pub fn touch(&mut self, now: UnixMs) {
        self.last_seen = self.last_seen.max(now);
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
