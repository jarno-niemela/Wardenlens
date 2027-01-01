//! The event WebSocket `GET /api/v1/events/ws` (ADR 0007 section 9): server push only, JSON text
//! frames, `wss` on the TLS listener and plain `ws` on loopback.
//!
//! Task #300 owns the socket's plumbing and the `camera_health` and `storage_alert` messages, fed
//! from the camera and storage ports; task #313 adds the `snapshot` and `event` messages, fed from
//! the events port ([`crate::with_events`]). Credential re-validation (`4401`, `1011`, #490) is in [`crate::revalidation`]; the
//! upgrade's own lookup is the layer's, bounded by the same 16 lookup permits and 2 s deadline as
//! every REST route (in the wiring's store adapter).
//!
//! * **Auth and order of refusals.** The one authentication layer runs first (the route's row
//!   is `Csrf::OriginOnly`: a cookie upgrade requires an allowed `Origin`, a bearer client may
//!   omit it). Then the upgrade headers are checked (`400`), then the per-principal cap (`429`),
//!   then the global cap (`503`), both with `Retry-After: 5`. A refusal never holds a cap slot.
//!   Credentials are never read from the URL.
//! * **Limits.** Inbound: 125 bytes as both `max_message_size` and `max_frame_size`, so a larger
//!   frame is the library's error (answered `1009`); any data frame is `1008`. Outbound: at most
//!   4 KiB, checked before the send. `write_buffer_size` 4 KiB and `max_write_buffer_size`
//!   16 KiB, each message sent alone under a 5 s timeout. The read buffer is 4 KiB.
//! * **Plumbing.** The accept loop serves connections with upgrades (`serve_connection_with_upgrades`
//!   and `http1::Builder::with_upgrades`); the connection permit lives in the connection's guard,
//!   which the upgraded IO holds, so an upgraded socket keeps its permit until the task drops
//!   the socket. The socket's own cap [`Slot`](slots::Slot) is moved into the task. Shutdown is
//!   self-observed: the task selects on the [`ShutdownSignal`] and closes `1001`.

mod frame;
mod hub;
mod liveness;
mod message;
mod session;
mod shutdown;
mod slots;

#[cfg(test)]
pub(crate) mod tests;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Extension, State, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::http::header::RETRY_AFTER;
use axum::response::{IntoResponse, Response};
use wardenlens_core::camera::{CameraDirectory, CameraStatus};
use wardenlens_core::storage::StorageStatus;
use wardenlens_core::time::Clock;

pub(crate) use self::hub::Hub;
// The live video socket (#304) reuses the event socket's plumbing: the wire seam, the inbound
// rules, the close and the send under a bound, and the ping schedule.
pub(crate) use self::liveness::{Action, Liveness, PING_EVERY, PONG_WITHIN};
pub(crate) use self::session::{Flow, Wire, close_within, drain_ready, on_inbound, send_within};
pub use self::shutdown::{ShutdownSignal, ShutdownTrigger, shutdown_channel};
use self::slots::Refusal;
use crate::auth::Caller;
use crate::error::ErrorBody;
use crate::events::EventSettings;
use crate::revalidation::{LookupStart, Revalidate};

/// The inbound ceiling, set as both `max_message_size` and `max_frame_size` (ADR 0007 section 9).
const MAX_INBOUND: usize = frame::MAX_INBOUND_BYTES;
/// `write_buffer_size` (ADR 0007 section 9).
const WRITE_BUFFER: usize = 4 * 1024;
/// `max_write_buffer_size`: a stalled peer cannot grow a buffer past this.
const MAX_WRITE_BUFFER: usize = 16 * 1024;
/// The read buffer: nothing but control frames is ever read.
const READ_BUFFER: usize = 4 * 1024;

/// What the composition root decides about the event socket (ADR 0007 section 9 "Limits"), and
/// what it hands the router to follow: the caps, the service's stop signal and the wall clock.
/// Applied with [`with_event_socket`]; a router without it refuses every upgrade with `503`.
#[derive(Clone)]
pub struct EventSocketSettings {
    max_connections: usize,
    per_principal: usize,
    shutdown: ShutdownSignal,
    clock: Arc<dyn Clock + Send + Sync>,
    feed_capacity: usize,
    /// The events port, when the router has one ([`crate::with_events`]); without it the socket
    /// carries `camera_health` and `storage_alert` only.
    events: Option<EventSettings>,
}

impl EventSocketSettings {
    /// `api.event_ws_max_connections` and `api.event_ws_per_principal` (the config validates the
    /// ranges and that the second is not above the first; a larger value here is lowered to the
    /// global cap, since it could never be reached), the stop signal and the wall clock.
    #[must_use]
    pub fn new(
        max_connections: usize,
        per_principal: usize,
        shutdown: ShutdownSignal,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Self {
        Self {
            max_connections,
            per_principal: per_principal.min(max_connections),
            shutdown,
            clock,
            feed_capacity: hub::DEFAULT_FEED_CAPACITY,
            events: None,
        }
    }

    /// The same settings with the events port the router was given.
    pub(crate) fn with_event_port(mut self, events: EventSettings) -> Self {
        self.events = Some(events);
        self
    }

    /// The feed's capacity in messages (default 4,096, ADR 0007 section 9 "Lag"); a socket that
    /// falls this far behind gets `resync` and a fresh snapshot. The first socket to connect
    /// fixes it for the router.
    #[must_use]
    pub fn with_feed_capacity(mut self, capacity: usize) -> Self {
        self.feed_capacity = capacity;
        self
    }
}

impl std::fmt::Debug for EventSocketSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventSocketSettings")
            .field("max_connections", &self.max_connections)
            .field("per_principal", &self.per_principal)
            .field("feed_capacity", &self.feed_capacity)
            .finish_non_exhaustive()
    }
}

/// Gives `router` the event socket's settings. Call it once, on the finished router; a router
/// that never gets them answers `503` to every upgrade (fail closed).
pub fn with_event_socket(router: Router, settings: EventSocketSettings) -> Router {
    router.layer(Extension(settings))
}

fn refusal(status: StatusCode) -> Response {
    (status, [(RETRY_AFTER, "5")]).into_response()
}

/// The upgrade of the event socket.
#[utoipa::path(
    get,
    path = "/api/v1/events/ws",
    responses(
        (status = 101, description = "Switching protocols: the event WebSocket. Server push only: JSON text frames, each `{\"v\":1,\"type\":...}`; the client sends nothing (a data frame closes `1008`, a frame over 125 bytes `1009`). The frames are described by `crates/wardenlens-api/events-ws.schema.json`, not by this document."),
        (status = 400, description = "Not a valid WebSocket upgrade request", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "A cookie upgrade without an allowed `Origin`, or a foreign `Origin`; or `password_change_required` (the session's user must change a generated password first)", body = ErrorBody),
        (status = 429, description = "The principal already holds its share of event sockets; `Retry-After: 5`", body = ErrorBody),
        (status = 503, description = "Every event socket the service allows is open, or the credential lookup did not answer in time; `Retry-After: 5`", body = ErrorBody),
        (status = 500, description = "The service could not name an epoch for the socket", body = ErrorBody)
    )
)]
pub(crate) async fn events_ws<D, C, T>(
    State(hub): State<Arc<Hub<D, C, T>>>,
    Extension(caller): Extension<Caller>,
    settings: Option<Extension<EventSocketSettings>>,
    events: Option<Extension<EventSettings>>,
    checker: Option<Extension<Arc<dyn Revalidate>>>,
    Extension(lookup_start): Extension<LookupStart>,
    ws: WebSocketUpgrade,
) -> Response
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    let Some(Extension(settings)) = settings else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let settings = match events {
        Some(Extension(events)) => settings.with_event_port(events),
        None => settings,
    };
    // Without a way to re-validate, a socket would never learn its credential was revoked: fail
    // closed, as for missing settings.
    let Some(Extension(checker)) = checker else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(epoch) = hub.epoch.clone() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let slot = match hub.slots.try_acquire(
        caller.principal(),
        settings.max_connections,
        settings.per_principal,
    ) {
        Ok(slot) => slot,
        Err(Refusal::PerPrincipal) => return refusal(StatusCode::TOO_MANY_REQUESTS),
        Err(Refusal::Global) => return refusal(StatusCode::SERVICE_UNAVAILABLE),
    };
    // `L`: the layer's start of the credential lookup (required, like the caller: fail closed).
    let since = lookup_start.0;
    let revalidation = crate::revalidation::Revalidation {
        since,
        credential: caller.credential(),
        checker,
    };
    ws.read_buffer_size(READ_BUFFER)
        .write_buffer_size(WRITE_BUFFER)
        .max_write_buffer_size(MAX_WRITE_BUFFER)
        .max_message_size(MAX_INBOUND)
        .max_frame_size(MAX_INBOUND)
        .accept_unmasked_frames(false)
        .on_upgrade(move |socket| session::run(socket, hub, slot, epoch, settings, revalidation))
}
