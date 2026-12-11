//! The URLs a page may hand to the browser itself (#649, SEC-10).
//!
//! A request made by the browser (a media fetch, a stream, a socket) does not pass through the hooked
//! [`Client`](super::client::Client), so a `401` there does not end the session unless the page handles it. The way to
//! an API URL is therefore a choke point: `build_url` is visible only inside `crate::api`, `Op::path` is an opaque
//! [`OpPath`](super::ops::OpPath) whose text only `crate::api` can read, and a page gets the few URLs it needs from
//! the typed functions below, each for one operation and none taking a path, so that no page can name an API path or
//! build a URL for an operation of its choosing. That the pages that call these handle the `401` themselves is
//! `tests/api_401_scan.rs`'s `fetch_media` pin and review; the compiler enforces the rest:
//!
//! ```compile_fail,E0624
//! // A page (or any crate user) cannot read an operation's path ...
//! let _ = wardenlens_ui::api::ops::GET_CLIP.path.as_str();
//! ```
//!
//! ```compile_fail,E0277
//! // ... nor print it ...
//! let _ = format!("{}", wardenlens_ui::api::ops::GET_CLIP.path);
//! ```
//!
//! ```compile_fail,E0603
//! // ... nor build a URL for an operation of its choosing.
//! use wardenlens_ui::api::client::build_url;
//! ```
//!
//! The error codes in those `compile_fail` blocks are documentation only: stable rustdoc does not check them (it passes
//! a block that fails to compile for any reason; the codes are checked only under `RUSTC_BOOTSTRAP=1 cargo test --doc`).
//! What the doctests prove on stable is that these three lines do not compile; why each does not is the code named
//! beside it, and the visibility (`pub(in crate::api)`) and the missing `Display` are read in `ops.rs` and `client.rs`.
//!
//! What a page may do is ask for one of the typed URLs:
//!
//! ```
//! let url = wardenlens_ui::api::urls::recap_url("cam-1").unwrap_or_default();
//! assert!(url.ends_with("/cam-1/recap"));
//! ```

use super::client::{ApiError, build_url};
use super::ops::{EVENTS_WS, GET_CLIP, GET_RECAP, LIVE_STREAM, LIVE_STREAM_WS};

/// The two live stream operations of a tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveStream {
    /// The stream over a plain `fetch` (`LIVE_STREAM`).
    Http,
    /// The same stream over a WebSocket (`LIVE_STREAM_WS`).
    Ws,
}

/// The URL of the clip `from..to` of `camera` (`from` and `to` are RFC 3339; `download` asks for an attachment).
///
/// # Errors
///
/// The [`ApiError`] `build_url` gives for a camera id that is not a path segment.
pub fn clip_url(camera: &str, from: &str, to: &str, download: bool) -> Result<String, ApiError> {
    let mut query = vec![("from", from), ("to", to)];
    if download {
        query.push(("download", "1"));
    }
    build_url(&GET_CLIP, &[("id", camera)], &query)
}

/// The URL of the recap of `camera`.
///
/// # Errors
///
/// The [`ApiError`] `build_url` gives for a camera id that is not a path segment.
pub fn recap_url(camera: &str) -> Result<String, ApiError> {
    build_url(&GET_RECAP, &[("id", camera)], &[])
}

/// The path and query of a tile's live stream of `camera`: `stream` and `mode` are the `query()` values of
/// `stream::Role` and `stream::Mode`. The path is origin-relative; for the socket the page adds the scheme and host.
///
/// # Errors
///
/// The [`ApiError`] `build_url` gives for a camera id that is not a path segment.
pub fn live_stream_url(
    which: LiveStream,
    camera: &str,
    stream: &str,
    mode: &str,
) -> Result<String, ApiError> {
    let op = match which {
        LiveStream::Http => &LIVE_STREAM,
        LiveStream::Ws => &LIVE_STREAM_WS,
    };
    build_url(op, &[("id", camera)], &[("stream", stream), ("mode", mode)])
}

/// The origin-relative path of the event socket.
///
/// # Errors
///
/// None in practice (the operation has no parameters); the [`ApiError`] is `build_url`'s.
pub fn event_socket_url() -> Result<String, ApiError> {
    build_url(&EVENTS_WS, &[], &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(template: &str, camera: &str) -> String {
        template.replace("{id}", camera)
    }

    #[test]
    fn clip_url_has_the_query_in_table_order_and_download_only_when_asked() {
        let base = at(GET_CLIP.path.as_str(), "cam-1");
        assert_eq!(
            clip_url(
                "cam-1",
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:01:00Z",
                false
            ),
            Ok(format!(
                "{base}?from=2026-01-01T00%3A00%3A00Z&to=2026-01-01T00%3A01%3A00Z"
            ))
        );
        let with = clip_url("cam-1", "a", "b", true).unwrap_or_default();
        assert_eq!(with, format!("{base}?from=a&to=b&download=1"));
    }

    #[test]
    fn a_camera_that_is_not_a_segment_builds_nothing() {
        for bad in ["", "a/b", "..", "a?b", "a#b", "a b", "a%2fb"] {
            assert!(clip_url(bad, "a", "b", false).is_err(), "{bad:?}");
            assert!(recap_url(bad).is_err(), "{bad:?}");
            for which in [LiveStream::Http, LiveStream::Ws] {
                assert!(
                    live_stream_url(which, bad, "main", "all").is_err(),
                    "{bad:?}"
                );
            }
        }
    }

    #[test]
    fn each_typed_url_is_its_own_operation() {
        assert_eq!(recap_url("c"), Ok(at(GET_RECAP.path.as_str(), "c")));
        assert_eq!(
            live_stream_url(LiveStream::Http, "c", "sub", "keyframes"),
            Ok(format!(
                "{}?stream=sub&mode=keyframes",
                at(LIVE_STREAM.path.as_str(), "c")
            ))
        );
        assert_eq!(
            live_stream_url(LiveStream::Ws, "c", "main", "all"),
            Ok(format!(
                "{}?stream=main&mode=all",
                at(LIVE_STREAM_WS.path.as_str(), "c")
            ))
        );
        assert_ne!(LIVE_STREAM.path.as_str(), LIVE_STREAM_WS.path.as_str());
        assert_eq!(event_socket_url(), Ok(EVENTS_WS.path.as_str().to_owned()));
    }
}
