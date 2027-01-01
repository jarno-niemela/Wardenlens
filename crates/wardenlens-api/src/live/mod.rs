//! The live video route `GET /api/v1/cameras/{id}/live?stream=main|sub&mode=all|keyframes`
//! (ADR 0008 section 4, ticket #301): fragmented MP4 over a long-lived HTTP response.
//!
//! The body is the init segment, then one fragment per body frame, then the final `wlnd` box
//! (size 9, type `wlnd`, one byte: the end-reason code) and a clean end. The fragments come
//! from a hub subscription through the core [`LiveSource`] port, taken as a generic by
//! [`LiveSettings::new`]; this crate muxes nothing itself.
//!
//! * **Query.** `stream` defaults to `sub`, or `main` when the camera has no sub stream (the
//!   answer's `Wardenlens-Live-Stream` says which); an explicit `sub` for a camera without one is
//!   `404`. `mode` defaults to `all`. Anything else is `400` (see [`query`]).
//! * **Order of refusals** (ADR 0008 section 6 rule 4; the authentication and CSRF layers run
//!   before the handler). The client class first: a `Remote` client is `403 transport_not_allowed`
//!   (see [`class`]); then `400` (id, query), `404` (camera, stream), `503` (no settings given),
//!   the per-connection media-stream budget and live sub-cap (`503 use_ws`, `Retry-After: 5`), the
//!   per-principal cap `429`, the global cap `503` (both with `Retry-After: 5`), then the
//!   subscription, awaited for at most `live.sub_start_secs` (`503` with `Retry-After: 5` after
//!   it). A refusal holds no slot of any kind. `HEAD` is `405` (the route table's `Head::Reject`).
//! * **Per-connection budget.** The accept loop's [`ConnectionControl`] carries the connection's
//!   media-stream counter (`connection::MediaBudget`); the guard of an admitted stream lives in
//!   the response body (see `pump`). A request with no connection handle (a router driven
//!   without the accept loop) has no connection to count and is not budgeted.
//! * **One slot counter.** The per-principal and global caps are the API's one [`crate::slots`]
//!   counter, which the live WebSocket (see [`ws`], #304) shares with this route.
//! * **Bounds.** A streamed body is outside the request timeout (ADR 0004 section 9), so the
//!   pump (see the `pump` module) has its own: a chunk the peer does not take within
//!   `live.write_timeout_secs` aborts the connection and a stream with no fragment for
//!   `live.idle_media_secs` ends `source_lost`. The subscription is dropped at the first end.
//! * **Reuse.** [`feed::LiveFeed`] is the transport-independent init-then-fragments loop; the
//!   WebSocket transport (#304, [`ws`]) drives the same type, from the same hub subscription.
//!
//! * **Subscribe wait.** At most `live.sub_start_secs`, and never past **the request's start plus
//!   the request timeout minus 5 s**: `live.sub_start_secs` may be 30, which equals the request
//!   timeout, and the outer timeout would then answer `408` before the `503` with `Retry-After: 5`
//!   this route promises. The start is stamped by a layer [`with_live`] adds outside the whole
//!   stack ([`RequestStart`]), so time spent in authentication or the camera lookup shortens the
//!   wait instead of adding to it.
//!
//! * **Credential re-validation (ADR 0008 section 6, #504).** Every 30 s, on its own task and
//!   through the shared [`crate::revalidation`] logic (ticks from `L`, three failed periods): a
//!   definite revoke ends the stream with `wlnd` 4 (an end the peer must take like any chunk, or the
//!   connection is aborted, R9); the third failed period aborts the connection. A router with no
//!   checker or no `LookupStart` answers `503` (fail closed).
//!
//! Not here: the serve wiring (#302). The remote pool caps (`live.remote_streams`, which only the
//! live WebSocket uses: HTTP live refuses `Remote` clients) are the WebSocket's, in [`ws`], as is
//! its credential re-validation (#522: `end` `auth` and `4401`, `1011`, the same fail-closed
//! `503`).

pub(crate) mod capabilities;
mod class;
mod facts;
mod feed;
mod pump;
mod query;
pub(crate) mod ws;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wardenlens_core::camera::{CameraDirectory, CameraId, CameraStatus};
use wardenlens_core::live::{
    ClassifierConfig, ClientClass, ClientClassifier, LiveError, LiveInit, LiveItem, LiveLimits,
    LiveSource, LiveSubscription, Mode, Stream, Transport, transports,
};

use self::class::client_class;
use self::facts::{Facts, stamp_request_start};
use self::feed::LiveFeed;
use self::pump::{LiveBody, PumpEnds, pump};
use crate::ShutdownSignal;
use crate::auth::{BoxFuture, Caller, Principal};
use crate::cameras::CameraPorts;
use crate::connection::{ConnectionControl, MediaGuard, MediaRefusal};
use crate::error::{ErrorBody, coded_response};
use crate::revalidation::{self as revalidation, LookupStart, Revalidation};
use crate::slots::{Refusal, Slot, Slots};

/// What the composition root decides about live video, and what it hands the router to follow
/// ([`with_live`]): the hub as a [`LiveSource`], the validated limits and the service stop signal.
#[derive(Clone)]
pub struct LiveSettings {
    inner: Arc<SettingsInner>,
    classifier: Arc<ClientClassifier>,
}

struct SettingsInner {
    source: Box<dyn ErasedSource>,
    limits: LiveLimits,
    shutdown: ShutdownSignal,
    /// The live caps, every transport together (ADR 0008 section 7).
    slots: Arc<Slots>,
    /// The `remote` clients' share of them (`live.remote_streams`): taken by the WebSocket only.
    remote: Arc<Slots>,
}

impl LiveSettings {
    /// Live video from `source`, bounded by `limits` (`live.max_streams`,
    /// `live.max_streams_per_principal`, `live.sub_start_secs`, `live.write_timeout_secs`,
    /// `live.idle_media_secs`, `live.max_media_streams_per_connection`,
    /// `live.max_live_streams_per_connection`) and ended with `wlnd` code 5 when `shutdown` fires.
    ///
    /// Clients are classed with the default [`ClassifierConfig`] (loopback and private networks
    /// `Local`, everything else `Remote`) until [`LiveSettings::with_classifier`] says otherwise.
    #[must_use]
    pub fn new<L>(source: L, limits: LiveLimits, shutdown: ShutdownSignal) -> Self
    where
        L: LiveSource + Send + Sync + 'static,
    {
        Self {
            inner: Arc::new(SettingsInner {
                source: Box::new(SourceBox(source)),
                limits,
                shutdown,
                slots: Arc::default(),
                remote: Arc::default(),
            }),
            classifier: Arc::new(ClientClassifier::new(ClassifierConfig::default())),
        }
    }

    /// Classes clients with `classifier` (built from `live.local_networks`, the tailnet prefixes
    /// and `api.trusted_proxies`, ADR 0008 section 8) instead of the default lists.
    #[must_use]
    pub fn with_classifier(mut self, classifier: ClientClassifier) -> Self {
        self.classifier = Arc::new(classifier);
        self
    }

    /// The validated limits, for the transfer routes that share the per-connection budget and
    /// the download and clip caps (#395).
    pub(crate) fn limits(&self) -> LiveLimits {
        self.inner.limits
    }

    /// The class of a request from `peer` carrying `headers`: the one place the class is decided,
    /// for the HTTP route and for the live WebSocket (#304).
    pub(crate) fn client_class(
        &self,
        peer: Option<SocketAddr>,
        headers: &HeaderMap,
    ) -> ClientClass {
        client_class(&self.classifier, peer, headers)
    }
}

#[cfg(test)]
impl LiveSettings {
    /// Streams holding a cap slot now.
    pub(crate) fn open_streams(&self) -> usize {
        self.inner.slots.open()
    }

    /// Streams holding a slot of the remote pool now.
    pub(crate) fn open_remote_streams(&self) -> usize {
        self.inner.remote.open()
    }
}

impl std::fmt::Debug for LiveSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSettings")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

/// Gives `router` the live route's settings. Call it once, on the finished router; a router that
/// never gets them answers `503` to every live request (fail closed). It also stamps each
/// request's start outside every other layer (see the subscribe wait in the module docs).
pub fn with_live(router: Router, settings: LiveSettings) -> Router {
    router
        .layer(Extension(settings))
        .layer(axum::middleware::from_fn(stamp_request_start))
}

// The settings hold the source behind a private object-safe trait, so the router's own type
// parameters stay as they are: the routers are built before the hub exists.
trait ErasedSource: Send + Sync {
    fn subscribe<'a>(
        &'a self,
        camera: &'a CameraId,
        stream: Stream,
        mode: Mode,
    ) -> BoxFuture<'a, Result<BoxedSub, LiveError>>;
}

trait ErasedSub: Send {
    fn erased_init(&self) -> &LiveInit;
    fn erased_next(&mut self) -> BoxFuture<'_, LiveItem>;
}

struct Wrap<S>(S);

impl<S: LiveSubscription + Send> ErasedSub for Wrap<S> {
    fn erased_init(&self) -> &LiveInit {
        self.0.init()
    }

    fn erased_next(&mut self) -> BoxFuture<'_, LiveItem> {
        Box::pin(self.0.next())
    }
}

struct BoxedSub(Box<dyn ErasedSub>);

impl LiveSubscription for BoxedSub {
    fn init(&self) -> &LiveInit {
        self.0.erased_init()
    }

    fn next(&mut self) -> impl Future<Output = LiveItem> + Send {
        self.0.erased_next()
    }
}

struct SourceBox<L>(L);

impl<L: LiveSource + Send + Sync + 'static> ErasedSource for SourceBox<L> {
    fn subscribe<'a>(
        &'a self,
        camera: &'a CameraId,
        stream: Stream,
        mode: Mode,
    ) -> BoxFuture<'a, Result<BoxedSub, LiveError>> {
        Box::pin(async move {
            let sub = self.0.subscribe(camera, stream, mode).await?;
            Ok(BoxedSub(Box::new(Wrap(sub))))
        })
    }
}

fn retry_later(status: StatusCode) -> Response {
    (status, [(RETRY_AFTER, "5")]).into_response()
}

/// The answer for a subscribe that failed (one arm per cause, ERR-6).
fn subscribe_refusal(e: LiveError) -> Response {
    match e {
        LiveError::NoSuchCamera | LiveError::NoSuchStream => StatusCode::NOT_FOUND.into_response(),
        LiveError::CodecUnsupported => {
            coded_response(StatusCode::UNPROCESSABLE_ENTITY, "codec_unsupported")
        }
        // Retrying does not help (ADR 0008 section 1), so not a `503`.
        LiveError::BFramesUnsupported => {
            coded_response(StatusCode::UNPROCESSABLE_ENTITY, "b_frames_unsupported")
        }
        LiveError::SourceUnavailable | LiveError::ShuttingDown => {
            retry_later(StatusCode::SERVICE_UNAVAILABLE)
        }
        // `LiveError` is non-exhaustive: a cause added later is a plain `503`, never a stream.
        _ => retry_later(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// How long before the request timeout the subscribe wait must end, so the `503` comes first.
const SUBSCRIBE_MARGIN: Duration = Duration::from_secs(5);

/// The subscribe wait: `sub_start`, but not past `start` plus the request timeout less
/// [`SUBSCRIBE_MARGIN`]. Time already spent shortens it; none is left after the ceiling.
fn subscribe_wait(sub_start: Duration, start: Instant, now: Instant) -> Duration {
    let ceiling = crate::REQUEST_TIMEOUT.saturating_sub(SUBSCRIBE_MARGIN);
    let spent = now.saturating_duration_since(start);
    sub_start.min(ceiling.saturating_sub(spent))
}

/// The `503` of a budget refusal: the fixed code and `Retry-After: 5`.
fn media_refusal(refusal: MediaRefusal) -> Response {
    let mut resp = coded_response(StatusCode::SERVICE_UNAVAILABLE, refusal.code());
    resp.headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static("5"));
    resp
}

fn secs(n: u32) -> Duration {
    Duration::from_secs(u64::from(n))
}

/// Streams a camera's live video as fragmented MP4: the init segment, then fragments.
#[utoipa::path(
    get,
    path = "/api/v1/cameras/{id}/live",
    params(
        ("id" = String, Path, description = "Camera id: a lowercase slug of at most 32 characters"),
        ("stream" = Option<String>, Query, description = "`main` or `sub`. Defaults to `sub`, or `main` when the camera has no sub stream; the answer's `Wardenlens-Live-Stream` header says which."),
        ("mode" = Option<String>, Query, description = "`all` (every access unit, the default) or `keyframes`.")
    ),
    responses(
        (status = 200, description = "`video/mp4; codecs=\"...\"` with no `Content-Length`: the init segment, then one fragment per body frame, then a final `wlnd` box (9 bytes: size 9, type `wlnd`, one byte end-reason code: 1 restarted, 2 lagged, 3 source_lost, 4 auth, 5 shutdown) and a clean end. An end without `wlnd` counts as `source_lost`. Headers `Wardenlens-Live-Stream` and `Wardenlens-Live-Mode` name what was served.", content_type = "video/mp4", body = Vec<u8>),
        (status = 403, description = "A `remote` client may not use HTTP live (`transport_not_allowed`): it uses the WebSocket; or `password_change_required` (the session's user must change a generated password first)", body = ErrorBody),
        (status = 400, description = "A malformed camera id, or an unknown or duplicate query key, an unknown value or a query over 256 bytes", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 404, description = "No such camera, or an explicit `stream=sub` for a camera without a sub stream", body = ErrorBody),
        (status = 405, description = "`HEAD` and every method but `GET`", body = ErrorBody),
        (status = 422, description = "The stream cannot be served as live video: `codec_unsupported` or `b_frames_unsupported`", body = ErrorBody),
        (status = 429, description = "The principal already holds its share of live streams; `Retry-After: 5`", body = ErrorBody),
        (status = 500, description = "The camera directory is unavailable", body = ErrorBody),
        (status = 503, description = "Live video is not configured, every live stream the service allows is open, the connection holds its share of media streams (`use_ws`), the source has no media yet, or the credential lookup did not answer in time; `Retry-After: 5`", body = ErrorBody)
    )
)]
pub(crate) async fn live_stream<D, C>(
    State(ports): State<Arc<CameraPorts<D, C>>>,
    Path(id): Path<String>,
    uri: Uri,
    Extension(caller): Extension<Caller>,
    facts: Facts,
) -> Response
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
{
    // The class comes first (ADR 0008 section 6 rule 4): a refused class costs nothing else.
    if let Some(settings) = &facts.settings
        && !transports(settings.client_class(facts.peer, &facts.headers)).contains(&Transport::Http)
    {
        return coded_response(StatusCode::FORBIDDEN, "transport_not_allowed");
    }
    let target = match resolve(&ports, &id, &uri).await {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(settings) = facts.settings else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Without a way to re-validate, a stream would never learn its credential was revoked: fail
    // closed, holding nothing, as for missing settings.
    let (Some(checker), Some(LookupStart(since))) = (facts.checker, facts.lookup_start) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let limits = settings.inner.limits;
    let (media, slot) = match admit(&settings, facts.control.as_ref(), caller.principal()) {
        Ok(taken) => taken,
        Err(refusal) => return *refusal,
    };
    let (stream, mode) = (target.stream, target.mode);
    let sub = match open_subscription(&settings, &target, facts.started).await {
        Ok(sub) => sub,
        Err(refusal) => return *refusal,
    };
    let Ok(content_type) = HeaderValue::from_str(&sub.init().mime) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // The re-validation's ticks count from `L`; its task stops when the pump ends (ADR 0008 section 6).
    let watch = revalidation::spawn(Revalidation {
        since,
        credential: caller.credential(),
        checker,
    });
    let feed = LiveFeed::new(sub, secs(limits.idle_media_secs()));
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(pump(
        feed,
        tx,
        PumpEnds {
            write_timeout: secs(limits.write_timeout_secs()),
            shutdown: settings.inner.shutdown.clone(),
            control: facts.control,
            watch,
        },
        slot,
    ));
    stream_response(LiveBody::new(rx, media), content_type, stream, mode)
}

/// The `200` of an admitted stream: the body and the headers that say what it carries.
fn stream_response(
    body: LiveBody,
    content_type: HeaderValue,
    stream: Stream,
    mode: Mode,
) -> Response {
    let mut resp = Response::new(axum::body::Body::new(body));
    let h = resp.headers_mut();
    h.insert(CONTENT_TYPE, content_type);
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        "wardenlens-live-stream",
        HeaderValue::from_static(stream.as_str()),
    );
    h.insert(
        "wardenlens-live-mode",
        HeaderValue::from_static(mode.as_str()),
    );
    resp
}

/// What a live request asks for, resolved against the camera directory.
struct Target {
    id: CameraId,
    stream: Stream,
    mode: Mode,
}

/// The camera, stream and mode of a request, or the refusal: `400` (id, query), `404` (camera,
/// or an explicit `sub` for a camera without one), `500` (directory). The HTTP route and the
/// live WebSocket decide these the same way, here.
async fn resolve<D, C>(
    ports: &CameraPorts<D, C>,
    id: &str,
    uri: &Uri,
) -> Result<Target, Box<Response>>
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
{
    let status = |s: StatusCode| Box::new(s.into_response());
    let Ok(id) = CameraId::new(id) else {
        return Err(status(StatusCode::BAD_REQUEST));
    };
    let Ok(asked) = query::parse(uri.query()) else {
        return Err(status(StatusCode::BAD_REQUEST));
    };
    let camera = match ports.directory.get(&id).await {
        Ok(Some(camera)) => camera,
        Ok(None) => return Err(status(StatusCode::NOT_FOUND)),
        Err(_) => return Err(status(StatusCode::INTERNAL_SERVER_ERROR)),
    };
    let has_sub = camera.streams().sub.is_some();
    let stream = match asked.stream {
        Some(Stream::Sub) if !has_sub => return Err(status(StatusCode::NOT_FOUND)),
        Some(stream) => stream,
        None if has_sub => Stream::Sub,
        None => Stream::Main,
    };
    Ok(Target {
        id,
        stream,
        mode: asked.mode,
    })
}

/// The hub subscription for `target`, awaited for at most the subscribe wait (a holder of a slot
/// waits here and for nothing else); the refusal when there is none.
async fn open_subscription(
    settings: &LiveSettings,
    target: &Target,
    started: Instant,
) -> Result<BoxedSub, Box<Response>> {
    let wait = subscribe_wait(
        secs(settings.inner.limits.sub_start_secs()),
        started,
        Instant::now(),
    );
    match tokio::time::timeout(
        wait,
        settings
            .inner
            .source
            .subscribe(&target.id, target.stream, target.mode),
    )
    .await
    {
        Ok(Ok(sub)) => Ok(sub),
        Ok(Err(e)) => Err(Box::new(subscribe_refusal(e))),
        Err(_) => Err(Box::new(retry_later(StatusCode::SERVICE_UNAVAILABLE))),
    }
}

/// Takes what an admitted stream holds, in the order of ADR 0008 section 6 rule 4: the
/// connection's media-stream guard, then the per-principal cap, then the global cap. A refusal
/// drops what the earlier steps took, so it holds nothing. A request with no connection handle
/// has no connection to count and takes no guard.
fn admit(
    settings: &LiveSettings,
    control: Option<&ConnectionControl>,
    who: Principal,
) -> Result<(Option<MediaGuard>, Slot), Box<Response>> {
    let limits = settings.inner.limits;
    let media = match control {
        Some(c) => Some(
            c.media()
                .try_live(
                    limits.max_media_streams_per_connection(),
                    limits.max_live_streams_per_connection(),
                )
                .map_err(|r| Box::new(media_refusal(r)))?,
        ),
        None => None,
    };
    let slot = settings
        .inner
        .slots
        .try_acquire(
            who,
            usize::try_from(limits.max_streams()).unwrap_or(usize::MAX),
            usize::try_from(limits.max_streams_per_principal()).unwrap_or(usize::MAX),
        )
        .map_err(|refusal| {
            Box::new(match refusal {
                Refusal::PerPrincipal => retry_later(StatusCode::TOO_MANY_REQUESTS),
                Refusal::Global => retry_later(StatusCode::SERVICE_UNAVAILABLE),
            })
        })?;
    Ok((media, slot))
}
