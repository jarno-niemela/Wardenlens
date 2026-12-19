//! What the player takes from the live capabilities document (ADR 0008 section 8, task #570), as pure functions.
//!
//! The document is **untrusted input** to the page: the server may be old, broken, or not the one the page thinks it is.
//! Only three things are read, each validated alone, and a value that is missing or not valid is *not set* so that the
//! player's own detection (the negotiated protocol of the Performance API, and the refusals) decides, exactly as it did
//! before the document existed:
//!
//! * `recommended`: exactly `http` or `ws`, and it must be one of the document's own `transports` (a `remote` client told
//!   `http` contradicts itself, and is ignored);
//! * `limits.live_streams_per_connection`: an integer from 1 to 10, the range of ADR 0008 section 7;
//! * `limits.recap_window_secs` (#618): a whole number of seconds from [`MIN_RECAP_WINDOW_SECS`] to [`MAX_RECAP_WINDOW_SECS`], the
//!   server's recap window (its own range, so a value the server could not have configured is not believed). A value that is not set falls back to the page's default window (`motion::RECAP_WINDOW_FALLBACK_MS`).
//!
//! Nothing else of the document steers anything. No value read here is ever larger than [`MAX_LIVE_STREAMS`] (live tiles) or
//! [`MAX_RECAP_WINDOW_SECS`] (the recap window).

use serde_json::Value;

use super::plan::Transport;

/// The least live sub-cap the server accepts as configuration (`live.max_live_streams_per_connection`, ADR 0008 section 7).
pub const MIN_LIVE_STREAMS: u64 = 1;
/// The most live sub-cap the server accepts as configuration; a larger value in a document is not trusted.
pub const MAX_LIVE_STREAMS: u64 = 10;
/// The shortest recap window the page trusts, seconds: the bottom of the server's `recap.window_secs` range (60 to 3600, ADR
/// 0008 section 10; #724 narrowed it from 1 to match). A smaller value is not trusted (the page then uses its fallback).
pub const MIN_RECAP_WINDOW_SECS: u32 = 60;
/// The longest recap window the page trusts, seconds: the top of the server's `recap.window_secs` range (60 to 3600, ADR 0008
/// section 10). A larger value in a document is not trusted: believing one would ask the server for events it refuses, and it
/// bounds the page's arithmetic (SEC-2).
pub const MAX_RECAP_WINDOW_SECS: u32 = 3600;
/// How many entries of `transports` are looked at (the list is open, but a page knows two names).
pub const MAX_TRANSPORTS: usize = 16;

/// The validated part of the capabilities document the player uses. `None` fields mean "not known": detect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    /// The transport the server advises for this connection.
    pub recommended: Option<Transport>,
    /// How many HTTP live tiles one connection may carry (1 to 10).
    pub live_streams_per_connection: Option<usize>,
    /// The server's recap window, seconds ([`MIN_RECAP_WINDOW_SECS`] to [`MAX_RECAP_WINDOW_SECS`]); `None`: the page uses its fallback (#618).
    pub recap_window_secs: Option<u32>,
}

impl Capabilities {
    /// Nothing is known: the player detects, as before the document existed.
    pub const NONE: Self = Self {
        recommended: None,
        live_streams_per_connection: None,
        recap_window_secs: None,
    };

    /// Reads the three fields of a decoded document, each one alone: a field that is missing, of another type or out of
    /// range is not set and does not spoil the other. (The typed `LiveCapabilities` of `api::types` is the contract with
    /// the specification; the player reads the value leniently on purpose, because the server is untrusted.)
    #[must_use]
    pub fn from_value(doc: &Value) -> Self {
        let offered = |name: &str| {
            doc.get("transports")
                .and_then(Value::as_array)
                .is_some_and(|list| {
                    list.iter()
                        .take(MAX_TRANSPORTS)
                        .any(|entry| entry.as_str() == Some(name))
                })
        };
        let recommended = match doc.get("recommended").and_then(Value::as_str) {
            Some("http") if offered("http") => Some(Transport::Http),
            Some("ws") if offered("ws") => Some(Transport::Ws),
            _ => None,
        };
        let live_streams_per_connection = doc
            .get("limits")
            .and_then(|limits| limits.get("live_streams_per_connection"))
            .and_then(Value::as_u64)
            .filter(|n| (MIN_LIVE_STREAMS..=MAX_LIVE_STREAMS).contains(n))
            .and_then(|n| usize::try_from(n).ok());
        let recap_window_secs = doc
            .get("limits")
            .and_then(|limits| limits.get("recap_window_secs"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (MIN_RECAP_WINDOW_SECS..=MAX_RECAP_WINDOW_SECS).contains(n));
        Self {
            recommended,
            live_streams_per_connection,
            recap_window_secs,
        }
    }

    /// Reads a response body from raw bytes (the parse entry point for a caller that has no `Value`; the player reads
    /// the already-parsed document with [`Capabilities::from_value`]): a body that is not JSON is [`Capabilities::NONE`].
    #[must_use]
    pub fn from_body(body: &[u8]) -> Self {
        serde_json::from_slice::<Value>(body).map_or(Self::NONE, |doc| Self::from_value(&doc))
    }
}

#[cfg(test)]
#[path = "capabilities_tests.rs"]
mod tests;
