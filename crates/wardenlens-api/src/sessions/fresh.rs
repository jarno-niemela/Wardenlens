//! The fresh check (ADR 0020 section 5): a second secret that only the page's memory holds, so that
//! a copied cookie alone never gives or takes access.
//!
//! The server keeps the SHA-256 of the token in memory with the session it belongs to and a
//! monotonic start. It is over after [`VALID_SECS`], with its session, and at a restart.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use tokio::time::Instant;
use utoipa::ToSchema;
use wardenlens_core::session::{MAX_SESSIONS, MAX_SESSIONS_PER_USER, SessionDigest};
use wardenlens_core::user::UserId;

use crate::session_codec::RandomUnavailable;

/// The header that carries the token. It is never logged.
pub(crate) const FRESH_HEADER: HeaderName = HeaderName::from_static("x-wardenlens-fresh");
/// How long a check counts, seconds.
const VALID_SECS: u64 = 600;
const TOKEN_BYTES: usize = 32;
/// 32 bytes as unpadded base64url.
const TOKEN_CHARS: usize = 43;

/// A fresh check that was just made. `Debug` hides the token.
#[derive(Serialize, ToSchema)]
pub(crate) struct FreshCheck {
    /// 43 characters; send it as `X-Wardenlens-Fresh`, and keep it in memory only.
    fresh_token: String,
    /// How long it counts, seconds.
    valid_secs: u64,
}

impl std::fmt::Debug for FreshCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FreshCheck(<redacted>)")
    }
}

struct Entry {
    user: UserId,
    token_sha256: [u8; 32],
    since: Instant,
}

impl Entry {
    fn is_over(&self) -> bool {
        self.since.elapsed() >= Duration::from_secs(VALID_SECS)
    }
}

/// Drops the oldest of the entries that `counts` picks when they are `max` or more, so that one more
/// fits.
fn make_room(entries: &mut Entries, max: usize, counts: impl Fn(&Entry) -> bool) {
    let picked = || entries.iter().filter(|(_, e)| counts(e));
    if picked().count() < max {
        return;
    }
    if let Some(key) = picked().min_by_key(|(_, e)| e.since).map(|(key, _)| *key) {
        entries.remove(&key);
    }
}

type Entries = HashMap<[u8; 32], Entry>;

/// The valid tokens: one per session, at most [`MAX_SESSIONS_PER_USER`] of a user, so that nobody's
/// logins push out the check of another user, and at most [`MAX_SESSIONS`].
#[derive(Default)]
pub(super) struct FreshTokens {
    entries: Mutex<Entries>,
}

impl FreshTokens {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new token for `session` of `user`, in place of the one it had.
    ///
    /// # Errors
    /// [`RandomUnavailable`] when the OS random source fails; the session keeps what it had.
    pub(super) fn grant(
        &self,
        session: &SessionDigest,
        user: UserId,
    ) -> Result<FreshCheck, RandomUnavailable> {
        let mut token = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut token).map_err(|_| RandomUnavailable)?;
        let entry = Entry {
            user,
            token_sha256: Sha256::digest(token).into(),
            since: Instant::now(),
        };
        let mut entries = self.entries();
        // The sessions of old entries may be gone; nothing else tells this map.
        entries.retain(|_, e| !e.is_over());
        entries.remove(session.as_bytes());
        make_room(&mut entries, MAX_SESSIONS_PER_USER, |e| e.user == user);
        make_room(&mut entries, MAX_SESSIONS, |_| true);
        entries.insert(*session.as_bytes(), entry);
        Ok(FreshCheck {
            fresh_token: URL_SAFE_NO_PAD.encode(token),
            valid_secs: VALID_SECS,
        })
    }

    /// Whether the request carries, in exactly one header, the token that `session` was given and
    /// that is not over.
    pub(super) fn is_fresh(&self, session: &SessionDigest, headers: &HeaderMap) -> bool {
        let mut values = headers.get_all(FRESH_HEADER).iter();
        let (Some(value), None) = (values.next(), values.next()) else {
            return false;
        };
        if value.len() != TOKEN_CHARS {
            return false;
        }
        let Ok(token) = URL_SAFE_NO_PAD.decode(value.as_bytes()) else {
            return false;
        };
        let presented: [u8; 32] = Sha256::digest(token).into();
        self.entries()
            .get(session.as_bytes())
            .is_some_and(|e| !e.is_over() && bool::from(e.token_sha256.ct_eq(&presented)))
    }

    /// Ends the check of a session that is over.
    pub(super) fn forget(&self, session: &SessionDigest) {
        self.entries().remove(session.as_bytes());
    }
}

#[cfg(test)]
#[path = "fresh/tests.rs"]
mod tests;
