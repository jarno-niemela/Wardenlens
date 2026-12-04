//! The query of `GET /api/v1/cameras/{id}/live` (ADR 0008 section 4): `stream=main|sub` and
//! `mode=all|keyframes`, strictly. An unknown or duplicate key, an empty or unknown value (a
//! percent-encoded value is not decoded, so it is unknown), an empty pair and a query over 256
//! bytes are all refused; the caller answers `400`.

use wardenlens_core::live::{Mode, Stream};

/// The longest accepted query, in bytes (ADR 0008 section 4).
pub(super) const MAX_QUERY_BYTES: usize = 256;

/// What the query asked for. `stream` is `None` when it was not given (the default depends on
/// the camera).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LiveQuery {
    pub(super) stream: Option<Stream>,
    pub(super) mode: Mode,
}

/// The query was not acceptable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum QueryError {
    /// Longer than [`MAX_QUERY_BYTES`].
    #[error("the query is longer than {MAX_QUERY_BYTES} bytes")]
    TooLong,
    /// A pair that is empty or has no `=`.
    #[error("a query pair is empty or has no value")]
    Malformed,
    /// A key other than `stream` and `mode`.
    #[error("unknown query key")]
    UnknownKey,
    /// A key given more than once.
    #[error("duplicate query key")]
    DuplicateKey,
    /// A value that is not one of the documented ones.
    #[error("unknown query value")]
    BadValue,
}

/// Parses the raw query string of a request (`None` and `""` are the defaults).
pub(super) fn parse(raw: Option<&str>) -> Result<LiveQuery, QueryError> {
    let raw = raw.unwrap_or("");
    if raw.len() > MAX_QUERY_BYTES {
        return Err(QueryError::TooLong);
    }
    let mut stream = None;
    let mut mode = None;
    if raw.is_empty() {
        return Ok(LiveQuery {
            stream,
            mode: Mode::All,
        });
    }
    for pair in raw.split('&') {
        let (key, value) = pair.split_once('=').ok_or(QueryError::Malformed)?;
        match key {
            "stream" => {
                if stream.is_some() {
                    return Err(QueryError::DuplicateKey);
                }
                stream = Some(match value {
                    "main" => Stream::Main,
                    "sub" => Stream::Sub,
                    _ => return Err(QueryError::BadValue),
                });
            }
            "mode" => {
                if mode.is_some() {
                    return Err(QueryError::DuplicateKey);
                }
                mode = Some(match value {
                    "all" => Mode::All,
                    "keyframes" => Mode::Keyframes,
                    _ => return Err(QueryError::BadValue),
                });
            }
            _ => return Err(QueryError::UnknownKey),
        }
    }
    Ok(LiveQuery {
        stream,
        mode: mode.unwrap_or(Mode::All),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_length_bound_is_exactly_256_bytes() {
        // 256 bytes is within the bound (and then an unknown key); 257 is too long.
        assert_eq!(
            parse(Some(&format!("x={}", "y".repeat(MAX_QUERY_BYTES - 2)))),
            Err(QueryError::UnknownKey)
        );
        assert_eq!(
            parse(Some(&"x".repeat(MAX_QUERY_BYTES + 1))),
            Err(QueryError::TooLong)
        );
    }

    #[test]
    fn every_pair_outcome() {
        use Mode::{All, Keyframes};
        use Stream::{Main, Sub};
        let ok = |s, m| Ok(LiveQuery { stream: s, mode: m });
        let table: [(Option<&str>, Result<LiveQuery, QueryError>); 20] = [
            (None, ok(None, All)),
            (Some(""), ok(None, All)),
            (Some("stream=main"), ok(Some(Main), All)),
            (Some("stream=sub"), ok(Some(Sub), All)),
            (Some("mode=all"), ok(None, All)),
            (Some("mode=keyframes"), ok(None, Keyframes)),
            (Some("stream=sub&mode=keyframes"), ok(Some(Sub), Keyframes)),
            (
                Some("mode=keyframes&stream=main"),
                ok(Some(Main), Keyframes),
            ),
            (Some("stream="), Err(QueryError::BadValue)),
            (Some("stream=Main"), Err(QueryError::BadValue)),
            (Some("stream=%73ub"), Err(QueryError::BadValue)),
            (Some("mode=KEYFRAMES"), Err(QueryError::BadValue)),
            (Some("mode="), Err(QueryError::BadValue)),
            (Some("stream"), Err(QueryError::Malformed)),
            (Some("stream=main&"), Err(QueryError::Malformed)),
            (Some("&"), Err(QueryError::Malformed)),
            (Some("camera=x"), Err(QueryError::UnknownKey)),
            (Some("Stream=main"), Err(QueryError::UnknownKey)),
            (
                Some("stream=main&stream=main"),
                Err(QueryError::DuplicateKey),
            ),
            (
                Some("mode=all&mode=keyframes"),
                Err(QueryError::DuplicateKey),
            ),
        ];
        for (raw, want) in table {
            assert_eq!(parse(raw), want, "{raw:?}");
        }
    }
}
