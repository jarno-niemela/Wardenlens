//! The response for a non-`/api/` request.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::header::{
    ALLOW, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, VARY,
};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;

use super::assets::Asset;
use super::{Route, UiAssets, route};
use crate::connection::{AssetDeadline, ConnectionControl};
use http_body::Frame;

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_STORE: &str = "no-store";

/// Serves `req` from `ui`, or `404` for every path when no UI is loaded.
pub(crate) fn serve(ui: Option<&UiAssets>, req: &Request) -> Response {
    let Some(ui) = ui else {
        return plain(StatusCode::NOT_FOUND);
    };
    let (asset, cache) = match route(req.uri().path()) {
        Route::Index => (ui.index(), NO_STORE),
        Route::Asset(name) => match ui.hashed(name) {
            Some(asset) => (asset, IMMUTABLE),
            None => return plain(StatusCode::NOT_FOUND),
        },
        Route::NotFound => return plain(StatusCode::NOT_FOUND),
    };
    if req.method() != Method::GET && req.method() != Method::HEAD {
        let mut resp = plain(StatusCode::METHOD_NOT_ALLOWED);
        resp.headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
        return resp;
    }
    let accept = join_accept_encoding(req);
    let head = req.method() == Method::HEAD;
    // The total deadline of a public asset response (ADR 0010 section 5, #344): started here,
    // carried by the body (in chunks, see `Timed`) so it ends when hyper has taken the last chunk or
    // drops an abandoned body. A `HEAD`
    // has no body to take time; a request without a handle (a test router) has no deadline.
    let deadline = (!head)
        .then(|| req.extensions().get::<ConnectionControl>())
        .flatten()
        .map(ConnectionControl::start_asset_deadline);
    body(asset, cache, accepts_gzip(&accept), head, deadline)
}

/// The size of one body chunk of a timed asset: 16 KiB.
///
/// Small enough that the deadline guard (which lives in the body) is dropped only when hyper
/// takes the **last** chunk, with at most one chunk more than hyper's own send buffer between the
/// guard's end and the client; half of the h2 `max_frame_size` (32 KiB, ADR 0008 section 4), so
/// a chunk is never split into two `DATA` frames, and large enough that the 8 MiB per-file cap
/// is 512 polls, not a per-byte loop. `Bytes::split_to` shares the buffer: no copy.
pub(crate) const CHUNK: usize = 16 * 1024;

/// An asset's bytes in [`CHUNK`]-sized frames, holding the deadline guard until hyper drops the
/// body. A single-frame body would be dropped by hyper as soon as it took its only chunk into
/// its write buffer, long before the bytes reach a slow client, and the deadline would never
/// fire for it. The body reports the end of the stream only after the last chunk, so the guard
/// lives until hyper has polled the last chunk.
///
/// Residual, stated exactly: the deadline covers delivery **up to the last chunk handed to
/// hyper**. What sits behind that point is bounded by hyper's buffers: on HTTP/1 its write
/// buffer (about 408 KiB, `DEFAULT_MAX_BUFFER_SIZE`), on HTTP/2 its send buffer (`max_send_buf_size`,
/// 400 KiB) plus the last chunk. That tail is covered by the write stall (10 s) and the h2
/// keep-alive and idle bounds, not by the 120 s total: a window drip (one byte of window every
/// under 30 s) can hold the tail for about 30 s times its bytes (ADR 0010 section 5).
struct Timed {
    rest: Bytes,
    _deadline: AssetDeadline,
}

impl http_body::Body for Timed {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.rest.is_empty() {
            return Poll::Ready(None);
        }
        let n = self.rest.len().min(CHUNK);
        let chunk = self.rest.split_to(n);
        Poll::Ready(Some(Ok(Frame::data(chunk))))
    }

    fn is_end_stream(&self) -> bool {
        self.rest.is_empty()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(u64::try_from(self.rest.len()).unwrap_or(u64::MAX))
    }
}

/// A bodyless status response; a non-`/api/` error is never cacheable.
fn plain(status: StatusCode) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    resp
}

fn body(
    asset: &Asset,
    cache: &'static str,
    gzip: bool,
    head: bool,
    deadline: Option<AssetDeadline>,
) -> Response {
    let (bytes, encoded) = match (&asset.gzip, gzip) {
        (Some(gz), true) => (gz, true),
        _ => (&asset.raw, false),
    };
    let mut resp = Response::new(match (head, deadline) {
        (true, _) => Body::empty(),
        (false, Some(deadline)) => Body::new(Timed {
            rest: bytes.clone(),
            _deadline: deadline,
        }),
        (false, None) => Body::from(bytes.clone()),
    });
    let headers = resp.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(asset.content_type));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(bytes.len()));
    if encoded {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    if asset.gzip.is_some() {
        headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    resp
}

/// Every `Accept-Encoding` header value, comma-joined (a list may be split over lines).
fn join_accept_encoding(req: &Request) -> String {
    req.headers()
        .get_all(axum::http::header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(",")
}

/// Whether a request with this `Accept-Encoding` value takes `gzip` (ADR 0010 section 5):
/// `gzip` or `x-gzip` with a non-zero quality, or `*` with a non-zero quality when neither
/// is listed (an explicit `gzip;q=0` wins over `*`). Tokens compare case-insensitively; an
/// unparsable quality counts as not acceptable.
pub(super) fn accepts_gzip(value: &str) -> bool {
    let mut explicit: Option<bool> = None;
    let mut star = false;
    for item in value.split(',') {
        let mut parts = item.split(';');
        let token = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let ok = parts.all(|p| quality_nonzero(p.trim()));
        match token.as_str() {
            "gzip" | "x-gzip" => explicit = Some(explicit.unwrap_or(false) || ok),
            "*" => star = star || ok,
            _ => {}
        }
    }
    explicit.unwrap_or(star)
}

/// A parameter is fine unless it is a `q` value that is zero or malformed.
fn quality_nonzero(param: &str) -> bool {
    let Some((key, val)) = param.split_once('=') else {
        return true;
    };
    if !key.trim().eq_ignore_ascii_case("q") {
        return true;
    }
    let val = val.trim();
    let (int, frac) = val.split_once('.').unwrap_or((val, ""));
    let shape_ok = matches!(int, "0" | "1")
        && frac.len() <= 3
        && frac.bytes().all(|b| b.is_ascii_digit())
        && (int == "0" || frac.bytes().all(|b| b == b'0'));
    shape_ok && (int == "1" || frac.bytes().any(|b| b != b'0'))
}
