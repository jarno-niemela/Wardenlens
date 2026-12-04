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
//! * **Order of refusals.** `400` (id, query), `404` (camera, stream), `503` (no settings given),
//!   per-principal cap `429`, global cap `503` (both with `Retry-After: 5`, no slot held by a
//!   refusal), then the subscription, awaited for at most `live.sub_start_secs` (`503` with
//!   `Retry-After: 5` after it). `HEAD` is `405` (the route table's `Head::Reject`).
//! * **Bounds.** A streamed body is outside the request timeout (ADR 0004 section 9), so the
//!   pump (see the `pump` module) has its own: a chunk the peer does not take within
//!   `live.write_timeout_secs` aborts the connection and a stream with no fragment for
//!   `live.idle_media_secs` ends `source_lost`. The subscription is dropped at the first end.
//! * **Reuse.** [`feed::LiveFeed`] is the transport-independent init-then-fragments loop; the
//!   WebSocket transport (#304) drives the same type.
//!
//! * **Subscribe wait.** At most `live.sub_start_secs`, clamped to the request timeout minus 5 s
//!   (25 s): `live.sub_start_secs` may be 30, which equals the request timeout, and the outer
//!   timeout would then answer `408` before the `503` with `Retry-After: 5` this route promises.
//!
//! Not here: the per-connection media-stream budget and the client class (#500: they need the
//! accept loop's connection facts), the credential re-validation every 30 s (#504) and the serve
//! wiring (#302).

mod feed;
mod pump;
mod query;
mod slots;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use tokio::sync::mpsc;
use wardenlens_core::camera::{CameraDirectory, CameraId, CameraStatus};
use wardenlens_core::live::{
    LiveError, LiveInit, LiveItem, LiveLimits, LiveSource, LiveSubscription, Mode, Stream,
};

use self::feed::LiveFeed;
use self::pump::{LiveBody, PumpEnds, pump};
use self::slots::{Refusal, Slots};
use crate::ShutdownSignal;
use crate::auth::{BoxFuture, Caller};
use crate::cameras::CameraPorts;
use crate::connection::ConnectionControl;
use crate::error::{ErrorBody, coded_response};

/// What the composition root decides about live video, and what it hands the router to follow
/// ([`with_live`]): the hub as a [`LiveSource`], the validated limits and the service stop signal.
#[derive(Clone)]
pub struct LiveSettings {
    inner: Arc<SettingsInner>,
}

struct SettingsInner {
    source: Box<dyn ErasedSource>,
    limits: LiveLimits,
    shutdown: ShutdownSignal,
    slots: Arc<Slots>,
}

impl LiveSettings {
    /// Live video from `source`, bounded by `limits` (`live.max_streams`,
    /// `live.max_streams_per_principal`, `live.sub_start_secs`, `live.write_timeout_secs`,
    /// `live.idle_media_secs`) and ended with `wlnd` code 5 when `shutdown` fires.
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
            }),
        }
    }
}

#[cfg(test)]
impl LiveSettings {
    /// Streams holding a cap slot now.
    pub(crate) fn open_streams(&self) -> usize {
        self.inner.slots.open()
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
/// never gets them answers `503` to every live request (fail closed).
pub fn with_live(router: Router, settings: LiveSettings) -> Router {
    router.layer(Extension(settings))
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

/// The longest subscribe wait: the request timeout less 5 s, so the `503` comes first.
const SUBSCRIBE_CEILING: Duration = crate::REQUEST_TIMEOUT.saturating_sub(Duration::from_secs(5));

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
        (status = 400, description = "A malformed camera id, or an unknown or duplicate query key, an unknown value or a query over 256 bytes", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 404, description = "No such camera, or an explicit `stream=sub` for a camera without a sub stream", body = ErrorBody),
        (status = 405, description = "`HEAD` and every method but `GET`", body = ErrorBody),
        (status = 422, description = "The stream cannot be served as live video: `codec_unsupported` or `b_frames_unsupported`", body = ErrorBody),
        (status = 429, description = "The principal already holds its share of live streams; `Retry-After: 5`", body = ErrorBody),
        (status = 500, description = "The camera directory is unavailable", body = ErrorBody),
        (status = 503, description = "Live video is not configured, every live stream the service allows is open, the source has no media yet, or the credential lookup did not answer in time; `Retry-After: 5`", body = ErrorBody)
    )
)]
pub(crate) async fn live_stream<D, C>(
    State(ports): State<Arc<CameraPorts<D, C>>>,
    Path(id): Path<String>,
    uri: Uri,
    Extension(caller): Extension<Caller>,
    settings: Option<Extension<LiveSettings>>,
    control: Option<Extension<ConnectionControl>>,
) -> Response
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
{
    let Ok(id) = CameraId::new(&id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(asked) = query::parse(uri.query()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let camera = match ports.directory.get(&id).await {
        Ok(Some(camera)) => camera,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let has_sub = camera.streams().sub.is_some();
    let stream = match asked.stream {
        Some(Stream::Sub) if !has_sub => return StatusCode::NOT_FOUND.into_response(),
        Some(stream) => stream,
        None if has_sub => Stream::Sub,
        None => Stream::Main,
    };
    let Some(Extension(settings)) = settings else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let limits = settings.inner.limits;
    let slot = match settings.inner.slots.try_acquire(
        caller.principal(),
        usize::try_from(limits.max_streams()).unwrap_or(usize::MAX),
        usize::try_from(limits.max_streams_per_principal()).unwrap_or(usize::MAX),
    ) {
        Ok(slot) => slot,
        Err(Refusal::PerPrincipal) => return retry_later(StatusCode::TOO_MANY_REQUESTS),
        Err(Refusal::Global) => return retry_later(StatusCode::SERVICE_UNAVAILABLE),
    };
    // The wait for the first keyframe holds the slot (and nothing else): bounded here.
    let wait = secs(limits.sub_start_secs()).min(SUBSCRIBE_CEILING);
    let sub = match tokio::time::timeout(
        wait,
        settings.inner.source.subscribe(&id, stream, asked.mode),
    )
    .await
    {
        Ok(Ok(sub)) => sub,
        Ok(Err(e)) => return subscribe_refusal(e),
        Err(_) => return retry_later(StatusCode::SERVICE_UNAVAILABLE),
    };
    let Ok(content_type) = HeaderValue::from_str(&sub.init().mime) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let feed = LiveFeed::new(sub, secs(limits.idle_media_secs()));
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(pump(
        feed,
        tx,
        PumpEnds {
            write_timeout: secs(limits.write_timeout_secs()),
            shutdown: settings.inner.shutdown.clone(),
            control: control.map(|Extension(c)| c),
        },
        slot,
    ));
    let mut resp = Response::new(axum::body::Body::new(LiveBody::new(rx)));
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
        HeaderValue::from_static(asked.mode.as_str()),
    );
    resp
}
