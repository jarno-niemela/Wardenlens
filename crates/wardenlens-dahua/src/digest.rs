//! The `Authorization` header: HTTP Digest with `qop=auth` (RFC 7616 3.4) and, for a camera whose
//! opt-in is on, Basic (RFC 7617).

use aws_lc_rs::digest::{Context, SHA256};
use hyper::header::HeaderValue;
use md5::{Digest as _, Md5};
use secrecy::ExposeSecret as _;
use wardenlens_core::camera::Credential;
use zeroize::Zeroizing;

use crate::challenge::{Algorithm, DigestChallenge};
use crate::session_error::SessionError;

const HEX: &[u8; 16] = b"0123456789abcdef";
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

type Text = Zeroizing<Vec<u8>>;

fn hex(bytes: &[u8]) -> Text {
    let nibbles = bytes.iter().flat_map(|b| [b >> 4, b & 15]);
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len().saturating_mul(2)));
    out.extend(nibbles.filter_map(|n| HEX.get(usize::from(n))));
    out
}

/// The hash of `parts` joined with colons, in lower-case hex.
fn hash(algorithm: Algorithm, parts: &[&[u8]]) -> Text {
    let pieces = parts
        .iter()
        .enumerate()
        .flat_map(|(i, part)| [if i == 0 { b"".as_slice() } else { b":" }, *part]);
    match algorithm {
        Algorithm::Md5 => {
            let mut md5 = Md5::new();
            pieces.for_each(|p| md5.update(p));
            let mut out = Zeroizing::new([0_u8; 16]);
            md5.finalize_into((&mut *out).into());
            hex(&out[..])
        }
        Algorithm::Sha256 => {
            let mut sha256 = Context::new(&SHA256);
            pieces.for_each(|p| sha256.update(p));
            // The library keeps its output in a type that cannot be wiped.
            hex(sha256.finish().as_ref())
        }
    }
}

/// A fresh client nonce: 16 random bytes in hex (ADR 0012 5.2).
pub(crate) fn client_nonce() -> Result<Vec<u8>, SessionError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| SessionError::NoRandomness)?;
    Ok(hex(&bytes).to_vec())
}

/// Appends `name="value"`, escaped.
fn quoted(out: &mut Text, name: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b"=\"");
    for b in value {
        if matches!(b, b'"' | b'\\') {
            out.push(b'\\');
        }
        out.push(*b);
    }
    out.push(b'"');
}

/// The header value, marked sensitive. Fails for a control character in the user name.
fn header(text: &Text) -> Result<HeaderValue, SessionError> {
    let mut value =
        HeaderValue::from_bytes(text).map_err(|_| SessionError::CredentialNotSendable)?;
    value.set_sensitive(true);
    Ok(value)
}

/// The answer to `challenge` for `method` and `uri` (the request target as sent, note 2.3).
/// `count` is how often this nonce has been answered, this answer included.
pub(crate) fn digest_authorization(
    challenge: &DigestChallenge,
    credential: &Credential,
    method: &str,
    uri: &str,
    count: u32,
    client_nonce: &[u8],
) -> Result<HeaderValue, SessionError> {
    header(&digest_text(
        challenge,
        credential,
        method,
        uri,
        count,
        client_nonce,
    ))
}

/// Room for everything in an answer that does not depend on its inputs, the response included.
const FIXED_TEXT: usize = 256;

/// No answer is longer than this: every byte of a value may need a backslash.
fn answer_bound(challenge: &DigestChallenge, user: &[u8], uri: &str, client_nonce: &[u8]) -> usize {
    let opaque = challenge.opaque.as_deref().unwrap_or_default();
    [
        user,
        &challenge.realm,
        &challenge.nonce,
        uri.as_bytes(),
        client_nonce,
        opaque,
    ]
    .iter()
    .fold(FIXED_TEXT, |sum, value| {
        sum.saturating_add(value.len().saturating_mul(2))
    })
}

fn digest_text(
    challenge: &DigestChallenge,
    credential: &Credential,
    method: &str,
    uri: &str,
    count: u32,
    client_nonce: &[u8],
) -> Text {
    let user = credential.user.as_bytes();
    let password = credential.password.expose_secret().as_bytes();
    let algorithm = challenge.hash();
    let count = format!("{count:08x}");
    let a1 = hash(algorithm, &[user, &challenge.realm, password]);
    let a2 = hash(algorithm, &[method.as_bytes(), uri.as_bytes()]);
    let response = hash(
        algorithm,
        &[
            &a1,
            &challenge.nonce,
            count.as_bytes(),
            client_nonce,
            b"auth",
            &a2,
        ],
    );
    let bound = answer_bound(challenge, user, uri, client_nonce);
    let mut out = Zeroizing::new(Vec::with_capacity(bound));
    out.extend_from_slice(b"Digest ");
    quoted(&mut out, "username", user);
    quoted(&mut out, ", realm", &challenge.realm);
    quoted(&mut out, ", nonce", &challenge.nonce);
    quoted(&mut out, ", uri", uri.as_bytes());
    match challenge.algorithm {
        None => {}
        Some(Algorithm::Md5) => out.extend_from_slice(b", algorithm=MD5"),
        Some(Algorithm::Sha256) => out.extend_from_slice(b", algorithm=SHA-256"),
    }
    out.extend_from_slice(b", qop=auth, nc=");
    out.extend_from_slice(count.as_bytes());
    quoted(&mut out, ", cnonce", client_nonce);
    quoted(&mut out, ", response", &response);
    if let Some(opaque) = &challenge.opaque {
        quoted(&mut out, ", opaque", opaque);
    }
    out
}

/// The Basic answer. The password crosses the network in clear text, so the caller checks the
/// camera's opt-in. A colon in the user name would move the split to the wrong place.
pub(crate) fn basic_authorization(credential: &Credential) -> Result<HeaderValue, SessionError> {
    let user = credential.user.as_bytes();
    if user.contains(&b':') {
        return Err(SessionError::CredentialNotSendable);
    }
    let password = credential.password.expose_secret().as_bytes();
    let len = user.len().saturating_add(password.len()).saturating_add(1);
    let mut plain = Zeroizing::new(Vec::with_capacity(len));
    plain.extend_from_slice(user);
    plain.push(b':');
    plain.extend_from_slice(password);
    header(&base64(b"Basic ", &plain))
}

/// `prefix`, then `plain` in base64 with padding (RFC 4648 section 4). An encoding, not
/// cryptography; no base64 crate is among this crate's dependencies in ADR 0012 section 1.
fn base64(prefix: &[u8], plain: &[u8]) -> Text {
    let len = plain.len().div_ceil(3).saturating_mul(4);
    let mut out = Zeroizing::new(Vec::with_capacity(prefix.len().saturating_add(len)));
    out.extend_from_slice(prefix);
    for chunk in plain.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for (i, shift) in [18_u32, 12, 6, 0].into_iter().enumerate() {
            let digit = usize::try_from((bits >> shift) & 63)
                .ok()
                .filter(|_| i <= chunk.len())
                .and_then(|n| BASE64.get(n));
            out.push(digit.copied().unwrap_or(b'='));
        }
    }
    out
}

#[cfg(test)]
mod tests;
