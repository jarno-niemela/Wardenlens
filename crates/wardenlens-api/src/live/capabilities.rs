//! `GET /api/v1/live/capabilities` (ADR 0008 section 8, ticket #570): what this connection may use
//! for live video, and what the server advises.
//!
//! * **Same auth as the media routes.** The route table row is a viewer `GET` with the CSRF header
//!   for a cookie caller (`Csrf::Always`); a `HEAD` is the verdict of the `GET` row (the document
//!   opens no stream).
//! * **One classifier.** `client_class` is [`LiveSettings::client_class`], the function the HTTP
//!   route and the WebSocket use; the advice is [`wardenlens_core::live::recommended`], the one
//!   pure function. Nothing here classes a peer or picks a transport on its own.
//! * **This connection.** `http_version` is the version hyper parsed for this request and `tls`
//!   what the accept loop's handshake decided ([`ConnectionControl::tls`]); a request with no
//!   connection handle (a router driven without the accept loop) is reported as plain. A request
//!   whose version is not h2 is `http/1.1`: the fail-safe is the WebSocket.
//! * **`limits` are the effective values.** They are read from the [`LiveLimits`] the live routes
//!   and the hub enforce with and from the [`ClipLimits`] of the clip routes, never typed again;
//!   the one fixed number, h2's `max_concurrent_streams`, is the core constant the accept loop
//!   configures hyper with.
//! * **Fail closed.** A router with no live settings, or none for clips, answers `503`: the
//!   effective limits are unknown, and a guess would be a lie.

use axum::Json;
use axum::extract::Extension;
use axum::http::{StatusCode, Version};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;
use wardenlens_core::live::{
    ClientClass, ClipLimits, H2_MAX_CONCURRENT_STREAMS, HttpVersion, LiveLimits, Mode, Stream,
    recommended, transports,
};

use super::facts::Facts;
use crate::clips::ClipSettings;
use crate::connection::ConnectionControl;
use crate::error::ErrorBody;

/// The effective limits a client plans with (ADR 0008 section 8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct LiveCapabilityLimits {
    /// `live.max_streams`: live streams, every transport together.
    live_streams: u32,
    /// `live.max_streams_per_principal`.
    live_streams_per_principal: u32,
    /// `live.max_media_streams_per_connection`: live, clip, recap and download streams of one h2
    /// connection.
    media_streams_per_connection: u32,
    /// `live.max_live_streams_per_connection`: the live share of that budget; a player opens at
    /// most this many HTTP tiles and the rest over the WebSocket.
    live_streams_per_connection: u32,
    /// `live.remote_streams`: the live streams of `remote` clients.
    remote_streams: u32,
    /// `live.remote_streams_per_principal`.
    remote_streams_per_principal: u32,
    /// `max_concurrent_streams` of an h2 connection: fixed.
    h2_max_concurrent_streams: u32,
    /// `live.window_bytes`: the hard cap of one hub's retained window.
    live_window_bytes: u64,
    /// `clip.max_span_secs`: the longest requested clip range.
    clip_max_span_secs: u32,
    /// `clip.max_bytes`: the largest clip.
    clip_max_bytes: u64,
    /// The longest recap the server cuts: the smaller of `recap.max_secs` and `clip.max_span_secs` (the value the recap
    /// route enforces).
    recap_max_secs: u32,
    /// `recap.window_secs`: a recap considers events that ended within this many seconds of now.
    recap_window_secs: u32,
}

/// What this connection may use for live video and what the server advises.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct LiveCapabilities {
    /// `local` or `remote`: how the server classes this client (`live.local_networks`,
    /// `api.trusted_proxies`).
    client_class: &'static str,
    /// Whether this connection runs over TLS.
    tls: bool,
    /// `h2` or `http/1.1`: the HTTP version of this connection.
    http_version: &'static str,
    /// The live transports this client may use: `http` and `ws` for a `local` client, `ws` only for
    /// a `remote` one. An open list.
    transports: Vec<&'static str>,
    /// The advised transport: `http` only on an h2 connection from a `local` client, `ws` otherwise.
    recommended: &'static str,
    /// The stream names a live request accepts.
    streams: Vec<&'static str>,
    /// The mode names a live request accepts.
    modes: Vec<&'static str>,
    /// The effective limits.
    limits: LiveCapabilityLimits,
}

/// The `http_version` of a request: only an exact HTTP/2 is `h2`, everything else (HTTP/1.x, a
/// version nothing here serves) is `http/1.1`, the fail-safe that makes the advice `ws`.
pub(crate) fn http_version(version: Version) -> HttpVersion {
    if version == Version::HTTP_2 {
        HttpVersion::H2
    } else {
        HttpVersion::Http11
    }
}

/// The document for a `class` client on a `version` connection that is (`tls`) or is not TLS.
pub(crate) fn document(
    class: ClientClass,
    version: HttpVersion,
    tls: bool,
    live: &LiveLimits,
    clip: &ClipLimits,
) -> LiveCapabilities {
    LiveCapabilities {
        client_class: class.as_str(),
        tls,
        http_version: version.as_str(),
        transports: transports(class).iter().map(|t| t.as_str()).collect(),
        recommended: recommended(class, version).as_str(),
        streams: [Stream::Main, Stream::Sub]
            .iter()
            .map(|s| s.as_str())
            .collect(),
        modes: [Mode::All, Mode::Keyframes]
            .iter()
            .map(|m| m.as_str())
            .collect(),
        limits: LiveCapabilityLimits {
            live_streams: live.max_streams(),
            live_streams_per_principal: live.max_streams_per_principal(),
            media_streams_per_connection: live.max_media_streams_per_connection(),
            live_streams_per_connection: live.max_live_streams_per_connection(),
            remote_streams: live.remote_streams(),
            remote_streams_per_principal: live.remote_streams_per_principal(),
            h2_max_concurrent_streams: H2_MAX_CONCURRENT_STREAMS,
            live_window_bytes: live.window_bytes(),
            clip_max_span_secs: clip.max_span_secs(),
            clip_max_bytes: clip.max_bytes(),
            recap_max_secs: clip.recap_cap_secs(),
            recap_window_secs: clip.recap_window_secs(),
        },
    }
}

/// What this connection may use for live video, and what the server advises.
#[utoipa::path(
    get,
    path = "/api/v1/live/capabilities",
    responses(
        (status = 200, description = "The capabilities document: this client's class, this connection's TLS and HTTP version, the transports it may use, the recommended one (`http` only on an h2 connection from a `local` client, `ws` otherwise), the stream and mode names, and the effective limits", body = LiveCapabilities),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "A cookie-authenticated request without the CSRF header (`csrf_failed`); or `password_change_required` (the session's user must change a generated password first)", body = ErrorBody),
        (status = 503, description = "Live video or the clip caps are not configured, so the effective limits are unknown", body = ErrorBody)
    )
)]
pub(crate) async fn live_capabilities(
    clips: Option<Extension<ClipSettings>>,
    facts: Facts,
) -> Response {
    let (Some(settings), Some(Extension(clips))) = (&facts.settings, clips) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let class = settings.client_class(facts.peer, &facts.headers);
    let tls = facts.control.as_ref().is_some_and(ConnectionControl::tls);
    let doc = document(
        class,
        http_version(facts.version),
        tls,
        &settings.inner.limits,
        &clips.limits(),
    );
    // The answer is about this connection and this peer; the router's own layer marks every `/api/` response `no-store`, so
    // nothing may reuse it for another.
    Json(doc).into_response()
}
