//! HTTP API for Wardenlens: the axum router, bearer-token authentication and the
//! generated `OpenAPI` document (ADR 0004).
//!
//! This crate builds a [`axum::Router`] and does not bind sockets or serve it; the
//! composition root does that. It talks to storage only through the
//! [`TokenStore`], [`CameraDirectory`], [`CameraStatus`], [`StorageStatus`], [`SegmentLister`] and
//! [`SegmentFiles`] traits from `wardenlens-core`,
//! taken as generics.
//!
//! # Middleware order
//!
//! Outermost first (layer 0 is the response-header layer, then 1 to 6):
//!
//! 0. `security_headers` (the `headers` module) sets the ADR 0010 header set on every response
//!    of the service, overriding anything an inner layer or handler set, and `Cache-Control:
//!    no-store` on every `/api/` response. Responses hyper writes before the router sees a
//!    request are outside it.
//!
//! Inside the layers one dispatcher splits on the exact, case-sensitive prefix `/api/`: the
//! API router, or the public UI side (`ui` module), which answers `404` for every path when no UI
//! bundle was supplied.
//!
//! # Authentication
//!
//! One layer (`auth`, ADR 0009 section 6, SEC-10) sits inside the API router, so it runs after the
//! router has matched the path. The row of the route table (`access`, the only place a route's
//! access is stated) is the one for the pattern the router matched. A request the router did not
//! match is `401` without a credential and `404` with one, and is never forwarded; a matched path
//! with no row at all is `403`; a matched path with rows for other methods is `405` with the table's
//! `Allow`, answered by the layer. For a `Public` row nothing is checked; otherwise the caller is
//! authenticated (a bearer token, or the session cookie when the router has sessions; an
//! `Authorization` header is the only credential then), the role is checked, then a cookie
//! caller's `Sec-Fetch-Site`, `Origin` and CSRF header (a bearer caller's `Origin` when present),
//! and only then does the handler run. It sits inside the layers below, so every refusal still gets
//! the security headers and the JSON error body.
//!
//! # Event WebSocket
//!
//! `GET /api/v1/events/ws` (ADR 0007 section 9, `events_ws` module) is an upgrade route behind the
//! same layer (row `Csrf::OriginOnly`). It needs the settings [`with_event_socket`] gives a finished
//! router (the caps, the stop signal, the wall clock); without them every upgrade is `503`. The
//! accept loop must serve connections with upgrades. The `snapshot` and `event` messages need the
//! events port [`with_events`] gives the finished router (see the `events` module); without it the
//! socket carries `camera_health` and `storage_alert` only.
//!
//! # Event list
//!
//! `GET /api/v1/events` (ADR 0007 section 12, `events` module) lists events newest first through
//! the same events port; without [`with_events`] it answers `503`.
//!
//! # Motion mask
//!
//! `GET` and `PUT /api/v1/cameras/{id}/motion-mask` (ADR 0017 section 8, `motion_mask` module) show and change the mask of a
//! camera through the port [`with_motion_masks`] gives a finished router; without it both answer `503`.
//!
//! # Clips and recaps
//!
//! `GET /api/v1/cameras/{id}/clip` and `/recap` (ADR 0008 section 10, `clips` module) are media
//! `GET` rows (`Head::Reject`, CSRF header for a cookie caller). They need the settings
//! [`with_clips`] gives a finished router (the clip caps, the wall clock and, for the recap, the
//! event listing); without them both answer `503`. A clip takes one slot of the download cap.
//!
//! # Live video
//!
//! `GET /api/v1/cameras/{id}/live` (ADR 0008 section 4, `live` module) streams fragmented MP4 from
//! a hub through the core `LiveSource` port. It needs the settings [`with_live`] gives a finished
//! router (the source, the validated limits, the stop signal); without them every request is `503`.
//!
//! `GET /api/v1/cameras/{id}/live/ws` (ADR 0008 section 5, `live::ws` module) is the same stream over
//! a WebSocket (subprotocol `wardenlens.v1`): a `Remote` client's only transport, any client's
//! choice. It is its own route, not the event socket, behind the same layer (row
//! `Csrf::OriginOnly`), with the HTTP route's caps (one counter) plus the remote pool
//! (`live.remote_streams`), and it needs the same [`with_live`] settings. Its text messages are
//! described by `crates/wardenlens-api/live-ws.schema.json`.
//!
//! `GET /api/v1/live/capabilities` (ADR 0008 section 8, `live::capabilities` module) is the discovery
//! document: this client's class, this connection's TLS and HTTP version, the transports it may use,
//! the recommended one (`http` only on an h2 connection from a `local` client) and the effective
//! limits. A viewer `GET` that needs the CSRF header of a cookie caller; it needs both
//! [`with_live`] and [`with_clips`] (the limits come from both), and is `503` without either.
//!
//! The layers wrap the whole router as **one service**, so the concurrency cap is global
//! (one semaphore for every route, method and unknown path), not per route.
//!
//! 1. `SetSensitiveRequestHeadersLayer` marks `Authorization`, `Cookie`, `Proxy-Authorization`
//!    `X-Wardenlens-Csrf` and `X-Wardenlens-Fresh` sensitive before anything can log them, so it must wrap the
//!    trace layer.
//! 2. `TraceLayer` logs requests and responses (headers redacted by 1). The span records
//!    the method and the path, never the query string; a path segment containing `wl_`
//!    (the token prefix) is redacted and the path is length-capped. The headers are logged
//!    once, in the request event, capped in count and size (see the `trace` module), so the
//!    response and failure events carry no header values. `SetSensitiveResponseHeadersLayer`
//!    marks `Set-Cookie` just inside it (a response passes outward, so a marker outside the trace
//!    layer would mark too late). A `5xx` logs one fixed-size
//!    `response failed` line.
//! 3. JSON error mapping turns bodyless error responses into `{"error": code}`.
//! 4. `ConcurrencyLimitLayer` caps in-flight requests. It takes its permit in `poll_ready`.
//! 5. `TimeoutLayer` answers `408` when a handler runs too long. Its timer starts at
//!    `call`, which comes after `poll_ready` has returned, so time spent waiting for a
//!    slot is not charged to the deadline whichever of 4 and 5 is outer. Only waiting
//!    that happens after `call` (inside a handler) counts against it.
//! 6. `RequestBodyLimitLayer` rejects bodies over 64 KiB with `413`.
//!
//! Neither limit covers a streamed response body: the recordings download has its own idle
//! timeout and download cap (see the `recordings` module). The connection cap and header
//! read timeout belong to the server, not to this router.
//!
//! # `OpenAPI` snapshot
//!
//! `docs/openapi.json` is a committed snapshot of the served document (pretty-printed, sorted
//! keys, trailing newline). `tests/openapi_snapshot.rs` compares it byte for byte and fails with
//! the first differing line. After an intended API change, rewrite it with
//! `WARDENLENS_BLESS=1 cargo test -p wardenlens-api --test openapi_snapshot` (only the exact
//! value `1` blesses) and commit the result.

mod access;
mod auth;
mod cameras;
mod clips;
mod connection;
mod error;
mod event_verdict;
mod events;
mod events_ws;
mod headers;
mod live;
mod motion_mask;
mod password;
mod recordings;
mod revalidation;
mod rfc3339;
mod routes;
mod session_codec;
mod sessions;
mod slots;
mod storage;
pub mod token;
mod trace;
mod transfer;
mod ui;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Extension, Request};
use axum::http::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, PROXY_AUTHORIZATION, SET_COOKIE,
};
use axum::http::{HeaderName, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use tower::limit::ConcurrencyLimitLayer;
use tower::{ServiceBuilder, ServiceExt as _};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::sensitive_headers::{
    SetSensitiveRequestHeadersLayer, SetSensitiveResponseHeadersLayer,
};
use tower_http::timeout::TimeoutLayer;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use wardenlens_core::auth_store::SessionStore;
use wardenlens_core::camera::{CameraDirectory, CameraStatus};
use wardenlens_core::storage::{SegmentFiles, SegmentLister, StorageStatus};
use wardenlens_core::time::Clock;
use wardenlens_core::token_store::TokenStore;

use crate::access::ROUTES;
use crate::auth::{AuthState, authorize};
use crate::cameras::CameraPorts;
pub use crate::clips::{ClipSettings, with_clips};
pub use crate::connection::{
    AbortSignal, AssetDeadline, ConnectionControl, ConnectionEnd, connection_control,
};
use crate::error::error_response;
pub use crate::events::{EventSettings, with_events};
pub use crate::events_ws::{
    EventSocketSettings, ShutdownSignal, ShutdownTrigger, shutdown_channel, with_event_socket,
};
use crate::headers::{is_api_path, security_headers};
pub use crate::live::{LiveSettings, with_live};
pub use crate::motion_mask::with_motion_masks;
pub use crate::password::{PasswordError, generate_password, hash_new_password, verify_stored};
use crate::recordings::{DOWNLOAD_IDLE, MAX_DOWNLOADS, RecordingPorts};
pub use crate::routes::with_remote_status;
pub use crate::session_codec::CsrfKey;
use crate::sessions::Sessions;
pub use crate::sessions::{SessionConfig, SessionSetupError, SessionUsers};
use crate::transfer::{Caps, DEFAULT_CAPS, Transfers};
pub use crate::ui::{
    MAX_ENTRIES, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_TOTAL_BYTES, UiAssets, UiAssetsError,
    UiFile, UiFileSpec,
};

/// Largest accepted request body: 64 KiB (Phase 1 has no upload routes).
const MAX_BODY_BYTES: usize = 64 * 1024;
/// Requests allowed in flight at once.
const MAX_IN_FLIGHT: usize = 64;
/// Deadline for a handler to produce its response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// No path is exempt from the authentication layer.
const NO_PATHS: &[&str] = &[];

/// Name of the bearer security scheme in the `OpenAPI` document.
const BEARER_SCHEME: &str = "bearer";
/// Name of the session-cookie security scheme (the cookie name depends on the deployment, ADR 0009
/// section 3.3; the document names the plain one).
const SESSION_SCHEME: &str = "session_cookie";

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            BEARER_SCHEME,
            SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Bearer).build()),
        );
        components.add_security_scheme(
            SESSION_SCHEME,
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("wl_session"))),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Wardenlens API", description = "API of the Wardenlens NVR."),
    modifiers(&SecurityAddon),
    security(("bearer" = []))
)]
struct ApiDoc;

/// Request-level limits; a struct so tests can shrink them.
#[derive(Clone, Copy)]
struct Limits {
    max_body_bytes: usize,
    max_in_flight: usize,
    timeout: Duration,
    /// How long a streamed chunk may wait for the client before the download is cut.
    download_idle: Duration,
    /// Downloads streaming at once (`api.max_downloads`).
    max_downloads: usize,
    /// Of which one principal may hold (`api.max_downloads_per_principal`).
    max_downloads_per_principal: usize,
    /// Clips and recaps streaming at once (`clip.max_concurrent`), a permit class of their own.
    clip_max_concurrent: usize,
    /// Of which one principal may hold (`clip.max_concurrent_per_principal`).
    clip_max_concurrent_per_principal: usize,
    /// Media streams one connection may hold (`live.max_media_streams_per_connection`).
    max_media_streams_per_connection: u32,
    /// The longest a download or clip may last.
    max_transfer: Duration,
}

const LIMITS: Limits = Limits {
    max_body_bytes: MAX_BODY_BYTES,
    max_in_flight: MAX_IN_FLIGHT,
    timeout: REQUEST_TIMEOUT,
    download_idle: DOWNLOAD_IDLE,
    max_downloads: MAX_DOWNLOADS,
    max_downloads_per_principal: DEFAULT_CAPS.downloads_per_principal,
    clip_max_concurrent: DEFAULT_CAPS.clips,
    clip_max_concurrent_per_principal: DEFAULT_CAPS.clips_per_principal,
    max_media_streams_per_connection: DEFAULT_CAPS.media_budget,
    max_transfer: DEFAULT_CAPS.max_transfer,
};

/// Replaces non-JSON error responses (from the limit layers, `404`, `405`) with the
/// JSON error body, keeping the status and every header (multi-valued ones included)
/// except `Content-Type` and `Content-Length`.
async fn json_errors(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let status = resp.status();
    let is_json = resp
        .headers()
        .get(CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"application/json"));
    if (status.is_client_error() || status.is_server_error()) && !is_json {
        let mut headers = std::mem::take(resp.headers_mut());
        headers.remove(CONTENT_TYPE);
        headers.remove(CONTENT_LENGTH);
        let mut replacement = error_response(status);
        for (name, value) in replacement.headers() {
            headers.insert(name.clone(), value.clone());
        }
        *replacement.headers_mut() = headers;
        return replacement;
    }
    resp
}

/// Wraps `router` in the documented middleware stack.
///
/// The layers are applied to the finished router as one service, not with
/// `Router::layer`: that would wrap every route and the fallback separately, each with
/// its own concurrency semaphore, and the cap would be per route instead of global.
fn with_layers(router: Router, limits: Limits) -> Router {
    let service = ServiceBuilder::new()
        .layer(middleware::from_fn(security_headers))
        .layer(SetSensitiveRequestHeadersLayer::new([
            AUTHORIZATION,
            COOKIE,
            PROXY_AUTHORIZATION,
            // The CSRF token of a session (ADR 0009 section 3.7).
            HeaderName::from_static("x-wardenlens-csrf"),
            // The token of a fresh check (ADR 0020 section 5).
            crate::sessions::FRESH_HEADER,
        ]))
        .layer(trace::layer())
        // The session cookie a login sets (ADR 0009 section 3.7). A response passes outward, so
        // this must be **inside** the trace layer for the trace layer to see it marked (the
        // request-side marker above is outside it for the same reason).
        .layer(SetSensitiveResponseHeadersLayer::new([SET_COOKIE]))
        .layer(middleware::from_fn(json_errors))
        .layer(ConcurrencyLimitLayer::new(limits.max_in_flight))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            limits.timeout,
        ))
        .layer(RequestBodyLimitLayer::new(limits.max_body_bytes))
        .service(router);
    Router::new().fallback_service(service)
}

fn build<S, D, C, T, R, F>(
    store: Arc<S>,
    directory: D,
    status: C,
    storage: T,
    recordings: R,
    files: F,
    limits: Limits,
) -> Router
where
    S: TokenStore + Send + Sync + 'static,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let extra = Extra {
        limits,
        ui: None,
        sessions: None,
        table: ROUTES,
    };
    build_with(store, directory, status, storage, recordings, files, extra)
}

/// What `build_with` adds to the ports: the limits, the optional UI bundle (ADR 0010) and the
/// optional session routes (ADR 0009), which authenticate themselves and so sit beside the
/// public routes, not behind the token layer. Both live under the one dispatcher and the one
/// layer stack, so the security headers stay outermost for every response.
struct Extra {
    limits: Limits,
    ui: Option<Arc<UiAssets>>,
    sessions: Option<sessions::Sessions>,
    /// The route table the layer enforces; [`ROUTES`] in the service, a variant in tests.
    table: &'static [access::Row],
}

/// The recordings routes' ports: the lister, the files and the transfer caps of `limits`.
fn recording_ports<R, F>(lister: R, files: F, limits: Limits) -> Arc<RecordingPorts<R, F>> {
    Arc::new(RecordingPorts {
        lister,
        files: Arc::new(files),
        transfers: Transfers::new(Caps {
            downloads: limits.max_downloads,
            downloads_per_principal: limits.max_downloads_per_principal,
            clips: limits.clip_max_concurrent,
            clips_per_principal: limits.clip_max_concurrent_per_principal,
            media_budget: limits.max_media_streams_per_connection,
            max_transfer: limits.max_transfer,
        }),
        idle: limits.download_idle,
    })
}

fn build_with<S, D, C, T, R, F>(
    store: Arc<S>,
    directory: D,
    status: C,
    storage: T,
    recordings: R,
    files: F,
    extra: Extra,
) -> Router
where
    S: TokenStore + Send + Sync + 'static,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let Extra {
        limits,
        ui,
        sessions,
        table,
    } = extra;
    let ports = Arc::new(CameraPorts { directory, status });
    let clip_cameras = Arc::clone(&ports);
    let storage = Arc::new(storage);
    let events = events_ws::Hub::new(Arc::clone(&ports), Arc::clone(&storage));
    // `build` takes only `OpenApiRouter` fragments (`routes!` with `#[utoipa::path]`), so
    // every route is documented by construction.
    // The handlers are generic over the ports, which `routes!` cannot spell with a turbofish,
    // so the ports are the router state and the handler types are inferred from it.
    let cameras = OpenApiRouter::<Arc<CameraPorts<D, C>>>::new()
        .routes(routes!(cameras::list_cameras))
        .routes(routes!(cameras::get_camera))
        .routes(routes!(live::live_stream))
        .routes(routes!(live::ws::live_ws))
        .with_state(ports);
    let storage = OpenApiRouter::<Arc<T>>::new()
        .routes(routes!(storage::get_storage))
        .with_state(storage);
    let events = OpenApiRouter::<Arc<events_ws::Hub<D, C, T>>>::new()
        .routes(routes!(events_ws::events_ws))
        .with_state(events);
    let recording_ports = recording_ports(recordings, files, limits);
    let clips = OpenApiRouter::<Arc<clips::ClipPorts<D, C, R, F>>>::new()
        .routes(routes!(clips::get_clip))
        .routes(routes!(clips::get_recap))
        .with_state(Arc::new(clips::ClipPorts {
            cameras: clip_cameras,
            recordings: Arc::clone(&recording_ports),
        }));
    let recordings = OpenApiRouter::<Arc<RecordingPorts<R, F>>>::new()
        .routes(routes!(recordings::list_recordings))
        .routes(routes!(recordings::download_segment))
        .with_state(recording_ports);
    let protected = OpenApiRouter::new()
        .merge(cameras)
        .merge(storage)
        .merge(events)
        .routes(routes!(events::list_events))
        .routes(routes!(event_verdict::set_event_verdict))
        .merge(motion_mask::routes())
        .routes(routes!(live::capabilities::live_capabilities))
        .merge(recordings)
        .merge(clips)
        .routes(routes!(routes::openapi_json));
    let public = OpenApiRouter::with_openapi(ApiDoc::openapi()).routes(routes!(routes::health));
    let (public, session_auth, open) = match sessions {
        Some(Sessions::Live { routes, auth }) => (public.merge(routes), Some(auth), NO_PATHS),
        // The `503` stand-ins refuse every request themselves, so the layer lets their paths by.
        Some(Sessions::Unavailable(routes)) => {
            (public.merge(routes), None, &sessions::UNAVAILABLE_PATHS[..])
        }
        None => (public, None, NO_PATHS),
    };
    let (router, doc) = public.merge(protected).split_for_parts();
    // The one authentication layer is applied with `Router::layer`, so it runs inside the router
    // after matching and sees the matched path pattern: that picks the row of the route table. It
    // wraps every route of the document, public ones included, and the fallback (an unmatched path
    // is `401` or `404`, never forwarded). Everything except the health and the login needs a
    // credential, so a caller without one learns nothing about which routes exist.
    // What the event socket re-validates with (ADR 0007 section 9): the same store and session
    // service the layer authenticates with.
    let revalidator: Arc<dyn revalidation::Revalidate> = Arc::new(auth::AuthRevalidator::new(
        Arc::clone(&store),
        session_auth.clone(),
    ));
    let auth = Arc::new(AuthState::new(store, session_auth, table, open));
    let router = router.layer(middleware::from_fn_with_state(auth, authorize::<S>));
    // Known limitation: the openapi handler needs the final document, which only exists
    // after the split, hence the extension layer.
    let api = router
        .layer(Extension(revalidator))
        .layer(Extension(Arc::new(doc)));
    // `/api/` (exactly, case sensitive) is the authenticated API; every other path is the
    // public UI side, `404` when no UI is loaded (ADR 0010 section 5). One service, so the
    // layers of `with_layers` still wrap everything once.
    let dispatch = Router::new().fallback(move |req: Request| {
        let api = api.clone();
        let ui = ui.clone();
        async move {
            if is_api_path(req.uri().path()) {
                let Ok(mut resp) = api.oneshot(req).await;
                // axum's method router adds `Allow` to whatever its layer answered; only the
                // layer's own `405` (after authentication) may carry it, so a refusal of a caller
                // without a credential has one shape for every path and method.
                if resp.status() != StatusCode::METHOD_NOT_ALLOWED {
                    resp.headers_mut().remove(axum::http::header::ALLOW);
                }
                resp
            } else {
                ui::serve(ui.as_deref(), &req)
            }
        }
    });
    with_layers(dispatch, limits)
}

/// Builds the API router with authentication and request limits applied.
///
/// `GET /api/v1/health` is open; every other route, and any unknown path, needs
/// `Authorization: Bearer <token>` checked against `store` (there is no cookie without sessions). The camera routes read
/// `directory` and `status`, the storage route reads `storage`, the recordings list reads
/// `recordings` and the download opens segments through `files` only; the API never sees a
/// credential, a vault, a path or a volume root.
pub fn router<S, D, C, T, R, F>(
    store: Arc<S>,
    directory: D,
    status: C,
    storage: T,
    recordings: R,
    files: F,
) -> Router
where
    S: TokenStore + Send + Sync + 'static,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    build(store, directory, status, storage, recordings, files, LIMITS)
}

/// [`router`] plus the web UI: `ui` is served publicly at `/`, the hashed `/assets/` paths and
/// the client routes (ADR 0010 section 5). Everything under `/api/` is exactly as in
/// [`router`].
pub fn router_with_ui<S, D, C, T, R, F>(
    store: Arc<S>,
    directory: D,
    status: C,
    storage: T,
    recordings: R,
    files: F,
    ui: UiAssets,
) -> Router
where
    S: TokenStore + Send + Sync + 'static,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let extra = Extra {
        limits: LIMITS,
        ui: Some(Arc::new(ui)),
        sessions: None,
        table: ROUTES,
    };
    build_with(store, directory, status, storage, recordings, files, extra)
}

/// The ports, configuration and optional UI bundle of the session routes (ADR 0009, ADR 0010).
pub struct SessionPorts<U, SS> {
    /// User lookup and the user's own preferences.
    pub users: U,
    /// Session storage.
    pub sessions: SS,
    /// The origin set, cookie and CSRF settings.
    pub config: SessionConfig,
    /// The wall clock, for expiry and the throttle.
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// The web UI to serve at non-`/api/` paths; `None` makes them `404`, as in [`router`].
    pub ui: Option<UiAssets>,
}

/// Like [`router`], plus the login, logout, session and preferences routes of ADR 0009 (under
/// `/api/`, behind the same dispatcher and the same outermost security-header layer) and, when
/// `sessions.ui` is set, the web UI. Every route under `/api/` takes a bearer token or the
/// session cookie, through the one layer and route table (ADR 0009 section 6); a cookie caller's
/// unsafe requests also need `Origin` and the CSRF header.
///
/// # Errors
/// [`SessionSetupError`] when the random source or the Argon2 hasher fails at start-up.
pub fn router_with_sessions<S, D, C, T, R, F, U, SS>(
    store: Arc<S>,
    directory: D,
    status: C,
    storage: T,
    recordings: R,
    files: F,
    sessions: SessionPorts<U, SS>,
) -> Result<Router, SessionSetupError>
where
    S: TokenStore + Send + Sync + 'static,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
    U: SessionUsers + Send + Sync + 'static,
    SS: SessionStore + Send + Sync + 'static,
{
    let codec = password::PasswordCodec::new().map_err(sessions::setup_error)?;
    let service = sessions::SessionService::new(
        sessions.users,
        sessions.sessions,
        sessions.config,
        sessions.clock,
        Arc::new(codec),
    )?;
    let extra = Extra {
        limits: LIMITS,
        ui: sessions.ui.map(Arc::new),
        sessions: Some(sessions::routes(service)),
        table: ROUTES,
    };
    Ok(build_with(
        store, directory, status, storage, recordings, files, extra,
    ))
}

/// [`router`] (and the UI when `ui` is set) with the session and preferences paths answering `503`
/// to every request: for a service that could not load or create its CSRF key (ADR 0009 section
/// 3.2). The bearer-token API, the health route, the headers and the UI are exactly as in
/// [`router_with_sessions`]; only the cookie routes are refused, so recording and the token API
/// are not affected by a damaged `auth_keys` row.
pub fn router_with_sessions_unavailable<S, D, C, T, R, F>(
    store: Arc<S>,
    directory: D,
    status: C,
    storage: T,
    recordings: R,
    files: F,
    ui: Option<UiAssets>,
) -> Router
where
    S: TokenStore + Send + Sync + 'static,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let extra = Extra {
        limits: LIMITS,
        ui: ui.map(Arc::new),
        sessions: Some(sessions::unavailable_routes()),
        table: ROUTES,
    };
    build_with(store, directory, status, storage, recordings, files, extra)
}

#[cfg(test)]
mod tests;
