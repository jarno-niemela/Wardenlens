//! What the handler learns about the request besides its path and query: the live settings, the
//! accept loop's per-connection handle and TCP peer, the request's start and its headers
//! (ticket #500). One extractor, so the handler's arguments stay few and every fact is read from
//! the request the same way.

use std::convert::Infallible;
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, FromRequestParts, Request};
use axum::http::HeaderMap;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::Response;
use tokio::time::Instant;

use super::LiveSettings;
use crate::connection::ConnectionControl;

/// When a request reached the service: stamped by the outermost layer [`with_live`] adds.
///
/// [`with_live`]: super::with_live
#[derive(Debug, Clone, Copy)]
pub(crate) struct RequestStart(Instant);

/// The layer that stamps [`RequestStart`].
pub(super) async fn stamp_request_start(mut req: Request, next: Next) -> Response {
    req.extensions_mut().insert(RequestStart(Instant::now()));
    next.run(req).await
}

/// The facts of one live request. Each is `None` when the request carries none: a router that
/// never got [`LiveSettings`], or one driven without the accept loop.
pub(crate) struct Facts {
    pub(super) settings: Option<LiveSettings>,
    pub(super) control: Option<ConnectionControl>,
    /// The TCP peer as the accept loop reports it (`ConnectInfo`).
    pub(super) peer: Option<SocketAddr>,
    /// The request's start; the moment the handler was entered when no layer stamped it.
    pub(super) started: Instant,
    pub(super) headers: HeaderMap,
}

impl<S: Sync> FromRequestParts<S> for Facts {
    type Rejection = Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Infallible>> + Send {
        let entered = Instant::now();
        std::future::ready(Ok(Self {
            settings: parts.extensions.get::<LiveSettings>().cloned(),
            control: parts.extensions.get::<ConnectionControl>().cloned(),
            peer: parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(addr)| *addr),
            started: parts
                .extensions
                .get::<RequestStart>()
                .map_or(entered, |RequestStart(at)| *at),
            headers: parts.headers.clone(),
        }))
    }
}
