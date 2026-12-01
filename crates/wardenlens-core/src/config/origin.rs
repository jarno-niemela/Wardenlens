//! The grammar of an `api.allowed_origins` entry (ADR 0009 section 8.2), no I/O.
//!
//! An entry is `scheme://host[:port]` and nothing else. The scheme is `https`, or `http` only for
//! a loopback host (`localhost`, `127.0.0.1`, `[::1]`). The host is ASCII: a reg-name (letters,
//! digits, `-`, `.`, no empty label) or a bracketed IPv6 literal. An internationalised name must
//! be written in its `xn--` form, so the later byte comparison cannot be fooled by a lookalike.
//! Scheme and host are lowercased, an IPv6 host is written in its canonical form and the port is
//! the effective one (80 or 443 when absent), so two spellings of one origin are a duplicate.

use std::net::Ipv6Addr;

use super::error::OriginProblem;

/// Longest accepted entry, bytes.
pub(super) const MAX_ORIGIN_BYTES: usize = 255;
/// Longest label of a host name, bytes (RFC 1035).
const MAX_LABEL_BYTES: usize = 63;

/// One validated, normalised allowed origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedOrigin {
    https: bool,
    host: String,
    port: u16,
}

impl AllowedOrigin {
    /// Whether the scheme is `https`.
    #[must_use]
    pub const fn is_https(&self) -> bool {
        self.https
    }

    /// The lowercased host; an IPv6 literal keeps its brackets and canonical form.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The effective port (the scheme's default when the entry has none).
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }
}

impl AllowedOrigin {
    /// Parses and normalises a request's `Origin` header value the same way a configured entry is,
    /// so the two compare as `(scheme, host, effective port)` (ADR 0009 section 4.2). A value that
    /// does not parse (`null`, a path, a wildcard, a non-loopback `http` origin) is an error: it
    /// can never be in the allowed set.
    ///
    /// # Errors
    /// [`OriginProblem`] naming the rule that failed.
    pub fn parse_header(text: &str) -> Result<Self, OriginProblem> {
        parse(text)
    }
}

/// Parses and normalises one entry.
pub(super) fn parse(text: &str) -> Result<AllowedOrigin, OriginProblem> {
    if text.len() > MAX_ORIGIN_BYTES {
        return Err(OriginProblem::TooLong);
    }
    let (scheme, rest) = text.split_once("://").ok_or(OriginProblem::NoScheme)?;
    let https = if scheme.eq_ignore_ascii_case("https") {
        true
    } else if scheme.eq_ignore_ascii_case("http") {
        false
    } else {
        return Err(OriginProblem::BadScheme);
    };
    if rest.contains('@') {
        return Err(OriginProblem::Userinfo);
    }
    if rest.contains(['/', '?', '#', '\\']) {
        return Err(OriginProblem::PathQueryOrFragment);
    }
    if rest.contains('*') {
        return Err(OriginProblem::Wildcard);
    }
    let (host, port) = split_host_port(rest)?;
    if !host.is_ascii() {
        return Err(OriginProblem::NonAsciiHost);
    }
    let host = normalise_host(host)?;
    let port = match port {
        None if https => 443,
        None => 80,
        Some(p) => parse_port(p)?,
    };
    if !https && !matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]") {
        return Err(OriginProblem::HttpNotLoopback);
    }
    Ok(AllowedOrigin { https, host, port })
}

/// Splits `host[:port]`; a bracketed IPv6 host is returned with its brackets.
fn split_host_port(rest: &str) -> Result<(&str, Option<&str>), OriginProblem> {
    if rest.starts_with('[') {
        let end = rest.find(']').ok_or(OriginProblem::BadHost)?;
        let (host, after) = rest.split_at(end.saturating_add(1));
        return match after {
            "" => Ok((host, None)),
            _ => after
                .strip_prefix(':')
                .map(|p| (host, Some(p)))
                .ok_or(OriginProblem::BadHost),
        };
    }
    match rest.split_once(':') {
        None => Ok((rest, None)),
        Some((host, port)) if !port.contains(':') => Ok((host, Some(port))),
        Some(_) => Err(OriginProblem::BadHost),
    }
}

fn normalise_host(host: &str) -> Result<String, OriginProblem> {
    if let Some(inner) = host.strip_prefix('[') {
        let inner = inner.strip_suffix(']').ok_or(OriginProblem::BadHost)?;
        let v6: Ipv6Addr = inner.parse().map_err(|_| OriginProblem::BadHost)?;
        return Ok(format!("[{v6}]"));
    }
    let lower = host.to_ascii_lowercase();
    let well_formed = !lower.is_empty()
        && lower.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= MAX_LABEL_BYTES
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    if well_formed {
        Ok(lower)
    } else {
        Err(OriginProblem::BadHost)
    }
}

fn parse_port(text: &str) -> Result<u16, OriginProblem> {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(OriginProblem::BadPort);
    }
    match text.parse::<u16>() {
        Ok(p) if p != 0 => Ok(p),
        _ => Err(OriginProblem::BadPort),
    }
}
