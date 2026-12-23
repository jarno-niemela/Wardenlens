//! The `WWW-Authenticate` header: which challenge the source answers (RFC 7616 3.3, note 10.1).

use thiserror::Error;

/// Longest `WWW-Authenticate` header field read, in bytes (ADR 0012 5.2).
pub const MAX_CHALLENGE_BYTES: usize = 1024;

/// Why a 401 without a refused credential cannot be answered. No credential was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ChallengeError {
    /// The response has no `WWW-Authenticate` header, or only empty ones.
    #[error("the camera asks for authentication without a challenge")]
    Missing,
    /// A `WWW-Authenticate` header is over [`MAX_CHALLENGE_BYTES`].
    #[error("the authentication challenge is longer than {MAX_CHALLENGE_BYTES} bytes")]
    TooLong,
    /// Basic is the only scheme on offer and the camera's opt-in is off. It would send the
    /// password in clear text (ADR 0002 item 15).
    #[error("the camera offers only basic authentication, which is not allowed for this camera")]
    BasicNotAllowed,
    /// No challenge this driver can answer: another scheme, a Digest that is malformed or needs
    /// an algorithm, `qop` or option outside ADR 0012 5.2, or no Digest and a header that is
    /// malformed or cannot be read to its end.
    #[error("the camera offers no authentication method this driver supports")]
    Unsupported,
}

/// The hash of a Digest challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Algorithm {
    Md5,
    Sha256,
}

/// A Digest challenge the source can answer, `qop=auth`. It has no `Debug`: it holds the nonce.
#[derive(Clone)]
pub(crate) struct DigestChallenge {
    pub(crate) realm: Vec<u8>,
    pub(crate) nonce: Vec<u8>,
    pub(crate) opaque: Option<Vec<u8>>,
    /// `None` when the challenge names none, which means MD5; the answer then names none either.
    pub(crate) algorithm: Option<Algorithm>,
    pub(crate) stale: bool,
}

/// The challenge to answer.
pub(crate) enum Offer {
    Digest(DigestChallenge),
    Basic,
}

/// Picks the challenge to answer from the `WWW-Authenticate` fields of one response: Digest with
/// SHA-256, else Digest with MD5, else Basic if `allow_basic` and no Digest is on offer at all
/// (a Digest this driver cannot answer does not open the way to Basic, and neither does a field
/// that cannot be read to its end: a Digest may be hidden in it).
pub(crate) fn select<'a>(
    fields: impl Iterator<Item = &'a [u8]>,
    allow_basic: bool,
) -> Result<Offer, ChallengeError> {
    let mut all = Vec::new();
    let mut readable = true;
    for field in fields {
        if field.len() > MAX_CHALLENGE_BYTES {
            return Err(ChallengeError::TooLong);
        }
        readable &= parse(field, &mut all);
    }
    if all.is_empty() && readable {
        return Err(ChallengeError::Missing);
    }
    let mut best: Option<DigestChallenge> = None;
    for digest in all.iter().filter_map(Challenge::digest) {
        if best.as_ref().is_none_or(|b| digest.hash() > b.hash()) {
            best = Some(digest);
        }
    }
    if let Some(digest) = best {
        return Ok(Offer::Digest(digest));
    }
    let offers = |scheme: &[u8]| all.iter().any(|c| c.scheme.eq_ignore_ascii_case(scheme));
    if !readable || offers(b"digest") || !offers(b"basic") {
        Err(ChallengeError::Unsupported)
    } else if allow_basic {
        Ok(Offer::Basic)
    } else {
        Err(ChallengeError::BasicNotAllowed)
    }
}

impl DigestChallenge {
    pub(crate) fn hash(&self) -> Algorithm {
        self.algorithm.unwrap_or(Algorithm::Md5)
    }
}

struct Challenge<'a> {
    scheme: &'a [u8],
    params: Vec<(&'a [u8], Vec<u8>)>,
    /// A parameter is repeated or cannot be read.
    malformed: bool,
}

impl Challenge<'_> {
    fn param(&self, name: &[u8]) -> Option<&Vec<u8>> {
        self.params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    fn is_true(&self, name: &[u8]) -> bool {
        self.param(name)
            .is_some_and(|v| v.eq_ignore_ascii_case(b"true"))
    }

    fn digest(&self) -> Option<DigestChallenge> {
        if self.malformed
            || !self.scheme.eq_ignore_ascii_case(b"digest")
            || self.is_true(b"userhash")
        {
            return None;
        }
        let algorithm = match self.param(b"algorithm") {
            None => None,
            Some(a) if a.eq_ignore_ascii_case(b"md5") => Some(Algorithm::Md5),
            Some(a) if a.eq_ignore_ascii_case(b"sha-256") => Some(Algorithm::Sha256),
            Some(_) => return None,
        };
        self.param(b"qop")?
            .split(|b| *b == b',')
            .find(|q| q.trim_ascii().eq_ignore_ascii_case(b"auth"))?;
        Some(DigestChallenge {
            realm: self.param(b"realm")?.clone(),
            nonce: self.param(b"nonce").filter(|n| !n.is_empty())?.clone(),
            opaque: self.param(b"opaque").cloned(),
            algorithm,
            stale: self.is_true(b"stale"),
        })
    }
}

/// Adds the challenges of one field to `all`. A name followed by `=` is a parameter of the
/// challenge before it, any other name starts a challenge. What cannot be read makes its challenge
/// malformed and ends the field. Returns `false` if that happened, if a parameter is repeated or
/// if a quoted value runs into other text: then a challenge may have been missed.
fn parse<'a>(field: &'a [u8], all: &mut Vec<Challenge<'a>>) -> bool {
    let first = all.len();
    let mut readable = true;
    let mut rest = field;
    loop {
        rest = skip(rest, |b| is_blank(b) || b == b',');
        if rest.is_empty() {
            return readable;
        }
        let (name, after) = split(rest, |b| is_blank(b) || matches!(b, b',' | b'=' | b'"'));
        let value = skip(after, is_blank).strip_prefix(b"=");
        match (all.get_mut(first..).and_then(<[_]>::last_mut), value) {
            (_, None) if !name.is_empty() => {
                all.push(Challenge {
                    scheme: name,
                    params: Vec::new(),
                    malformed: false,
                });
                rest = after;
            }
            (Some(challenge), Some(value)) if !name.is_empty() => {
                let Some((value, after)) = read_value(skip(value, is_blank)) else {
                    challenge.malformed = true;
                    return false;
                };
                let repeated = challenge.param(name).is_some();
                challenge.malformed |= repeated;
                readable &= !repeated && after.first().is_none_or(|b| is_blank(*b) || *b == b',');
                challenge.params.push((name, value));
                rest = after;
            }
            (last, _) => {
                if let Some(challenge) = last {
                    challenge.malformed = true;
                }
                return false;
            }
        }
    }
}

/// A quoted string, unescaped, or the bytes up to a blank or comma; and what follows it.
fn read_value(input: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let Some(mut rest) = input.strip_prefix(b"\"") else {
        let (value, after) = split(input, |b| is_blank(b) || b == b',');
        return (!value.is_empty()).then(|| (value.to_vec(), after));
    };
    let mut value = Vec::new();
    loop {
        match rest {
            [b'"', after @ ..] => return Some((value, after)),
            [b'\\', b, after @ ..] | [b, after @ ..] => {
                value.push(*b);
                rest = after;
            }
            [] => return None,
        }
    }
}

fn is_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t')
}

fn split(input: &[u8], stop: impl Fn(u8) -> bool) -> (&[u8], &[u8]) {
    let at = input.iter().position(|b| stop(*b)).unwrap_or(input.len());
    input.split_at_checked(at).unwrap_or((input, &[]))
}

fn skip(input: &[u8], what: impl Fn(u8) -> bool) -> &[u8] {
    split(input, |b| !what(b)).1
}

#[cfg(test)]
mod tests;
