//! The session codec (ADR 0009 section 3): id generation and digest, the CSRF token derived by
//! HMAC, and the cookie in both directions.
//!
//! The index only ever sees `sha256(id)`. The CSRF token is derived, not stored:
//! `base64url(HMAC-SHA256(csrf_key, "wardenlens-csrf-v1" || id bytes))`, checked with
//! `ring::hmac::verify`, which compares in constant time (no hand-written compare here).

use std::fmt;

use axum::http::HeaderMap;
use axum::http::header::COOKIE;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;
use sha2::{Digest as _, Sha256};
use wardenlens_core::session::{SESSION_ID_BYTES, SessionDigest, SessionId};

/// Domain separator of the CSRF derivation.
const CSRF_CONTEXT: &[u8] = b"wardenlens-csrf-v1";
/// Characters of a CSRF token (32 bytes, unpadded base64url).
pub(crate) const CSRF_TOKEN_CHARS: usize = 43;
/// Most bytes of the `Cookie` header fields together (ADR 0009 section 3.3).
const MAX_COOKIE_BYTES: usize = 4096;
/// Most cookie pairs across every field.
const MAX_COOKIE_PAIRS: usize = 64;

/// The OS random source failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RandomUnavailable;

impl fmt::Display for RandomUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the random source failed")
    }
}

impl std::error::Error for RandomUnavailable {}

/// A fresh session id: 32 bytes from the OS CSPRNG.
///
/// # Errors
/// [`RandomUnavailable`] when the OS random source fails.
pub(crate) fn new_session_id() -> Result<SessionId, RandomUnavailable> {
    let mut bytes = [0u8; SESSION_ID_BYTES];
    getrandom::fill(&mut bytes).map_err(|_| RandomUnavailable)?;
    Ok(SessionId::from_bytes(bytes))
}

/// `sha256(id bytes)`: all the store keeps.
pub(crate) fn digest(id: &SessionId) -> SessionDigest {
    SessionDigest::from_bytes(Sha256::digest(id.as_bytes()).into())
}

/// The per-install CSRF key (ADR 0009 section 3.2). `Debug` hides it.
#[derive(Clone)]
pub struct CsrfKey(hmac::Key);

impl CsrfKey {
    /// A key from its 32 stored bytes.
    #[must_use]
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, bytes))
    }
}

impl fmt::Debug for CsrfKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CsrfKey(<redacted>)")
    }
}

fn csrf_message(id: &SessionId) -> Vec<u8> {
    let mut msg = Vec::with_capacity(CSRF_CONTEXT.len().saturating_add(SESSION_ID_BYTES));
    msg.extend_from_slice(CSRF_CONTEXT);
    msg.extend_from_slice(id.as_bytes());
    msg
}

/// The CSRF token of a session: 43 characters, fixed for the life of the session.
pub(crate) fn csrf_token(key: &CsrfKey, id: &SessionId) -> String {
    URL_SAFE_NO_PAD.encode(hmac::sign(&key.0, &csrf_message(id)).as_ref())
}

/// Whether `presented` is the CSRF token of `id` under `key`. A wrong length, a character outside
/// the alphabet or padding is `false` before any comparison; the comparison itself is
/// `ring::hmac::verify`.
pub(crate) fn csrf_matches(key: &CsrfKey, id: &SessionId, presented: &str) -> bool {
    if presented.len() != CSRF_TOKEN_CHARS {
        return false;
    }
    let Ok(tag) = URL_SAFE_NO_PAD.decode(presented) else {
        return false;
    };
    hmac::verify(&key.0, &csrf_message(id), &tag).is_ok()
}

/// The cookie name: depends on whether the origin is secure (`__Host-` prefix) and on the
/// environment (staging gets its own name so a production and a staging listener on one host
/// name do not overwrite each other, ADR 0009 section 3.3).
pub(crate) fn cookie_name(secure: bool, staging: bool) -> &'static str {
    match (secure, staging) {
        (true, false) => "__Host-wl_session",
        (true, true) => "__Host-wl_staging_session",
        (false, false) => "wl_session",
        (false, true) => "wl_staging_session",
    }
}

/// The `Set-Cookie` value that carries a session: exactly the attributes of ADR 0009 section 3.3
/// (no `Domain`, no `Expires`).
pub(crate) fn set_cookie(name: &str, secure: bool, id: &SessionId, max_age_secs: u64) -> String {
    let secure_attr = if secure { " Secure;" } else { "" };
    format!(
        "{name}={}; Path=/;{secure_attr} HttpOnly; SameSite=Strict; Max-Age={max_age_secs}",
        id.expose_cookie_value()
    )
}

/// The clearing `Set-Cookie` of logout and of an invalid session: the same attributes with an
/// empty value and `Max-Age=0`.
pub(crate) fn clearing_cookie(name: &str, secure: bool) -> String {
    let secure_attr = if secure { " Secure;" } else { "" };
    format!("{name}=; Path=/;{secure_attr} HttpOnly; SameSite=Strict; Max-Age=0")
}

/// Reads the session id from every `Cookie` field (HTTP/2 sends crumbs as several fields, RFC 9113
/// section 8.2.3), joined with `; `. `None` is "no credential" and never a reason to clear the
/// cookie: it covers an oversized total (over 4096 bytes), more than 64 pairs, a malformed pair,
/// a **duplicate** of our name anywhere (cookie tossing, including one split across two fields)
/// and a value that is not 43 canonical base64url characters.
pub(crate) fn read_session_cookie(headers: &HeaderMap, name: &str) -> Option<SessionId> {
    let mut joined = String::new();
    for value in headers.get_all(COOKIE) {
        if !joined.is_empty() {
            joined.push_str("; ");
        }
        joined.push_str(value.to_str().ok()?);
        if joined.len() > MAX_COOKIE_BYTES {
            return None;
        }
    }
    let mut ours: Option<&str> = None;
    let mut pairs = 0usize;
    for pair in joined.split("; ") {
        pairs = pairs.saturating_add(1);
        if pairs > MAX_COOKIE_PAIRS {
            return None;
        }
        let (n, v) = pair.split_once('=')?;
        if n == name {
            if ours.is_some() {
                return None;
            }
            ours = Some(v);
        }
    }
    SessionId::parse(ours?).ok()
}

#[cfg(test)]
mod tests;
