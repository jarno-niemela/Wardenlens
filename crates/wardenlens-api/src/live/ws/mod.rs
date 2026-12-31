//! The live video WebSocket `GET /api/v1/cameras/{id}/live/ws?stream=main|sub&mode=all|keyframes`
//! (ADR 0008 section 5, ticket #304): the same fragmented MP4 as the HTTP route, for the clients
//! that may not use HTTP (`Remote`, section 8) and for any client that prefers it.
//!
//! **Its own route, not the event socket** (ADR 0008 section 5: "It is not the event socket").
//! `/api/v1/events/ws` is JSON only with its own limits and caps; this route has its own limits
//! and shares with ADR 0007's socket only the plumbing: the authentication layer and the `Origin`
//! rule (the route's row is `Csrf::OriginOnly`), the upgrade, the [`Wire`](crate::events_ws::Wire)
//! seam, the inbound rules, the ping schedule and the self-observed stop.
//!
//! * **Same hub, same bytes.** The route resolves the camera, stream and mode ([`super::resolve`])
//!   and subscribes ([`super::open_subscription`]) exactly as the HTTP route does, and drives the
//!   same [`LiveFeed`]: the init segment, then one fragment per binary message. There is no second
//!   muxer, and the bytes are those the HTTP body carries.
//! * **Class and transport (section 8).** A `Local` client may use both transports and a `Remote`
//!   client this one only, so the class does not refuse here; it picks the pool. A `Remote` stream
//!   also counts against the remote pool (`live.remote_streams`,
//!   `live.remote_streams_per_principal`), a partition of bandwidth that is part of the live caps,
//!   not in addition to them.
//! * **Order of refusals** (section 6 rule 4): the layer (authentication, `Origin`), then the
//!   upgrade (`400`, and `400` for a client that does not offer `wardenlens.v1`), then `400`
//!   (id, query), `404`, `503` (no settings), every per-principal cap (`429`) and then every
//!   global cap (`503`), both with `Retry-After: 5`, then the subscription, awaited for at most
//!   `live.sub_start_secs`. A refusal holds no slot of any kind. `HEAD` is `405` (the route
//!   table's `Head::Reject`).
//! * **Caps.** The slots are the HTTP route's (one counter, SEC-10): the live total and the
//!   per-principal live cap, plus, for a `Remote` client, the remote pool. The caps are checked
//!   in the ADR's order across both counters (see [`admit`]); a remote pool of zero is closed
//!   (`503`, never `429`). WebSocket streams are separate connections
//!   and do not count against the per-connection media-stream budget of HTTP (section 4). The
//!   slots move into the upgraded task and are released when it ends (section 5).
//! * **Credential re-validation** (section 6, #522). The upgrade needs the layer's checker and
//!   `LookupStart` (`L`) as the HTTP route does, else `503` before any slot is taken or any
//!   subscription made. The session re-validates every 30 s on a task of its own (the shared
//!   [`crate::revalidation`]): a revoke is `end` `auth` and `4401`, the third failed period `1011`;
//!   the loop's stop arm is in [`session`].
//! * **Limits** (section 5): subprotocol `wardenlens.v1`, no compression, inbound frame and
//!   message 4 KiB, read buffer 4 KiB, `write_buffer_size` 128 KiB (what the library fills before
//!   it writes, not the memory bound), `max_write_buffer_size` [`MAX_WRITE_BUFFER`] (one maximum
//!   message plus 8 KiB: this is what bounds what one slow reader pins), outbound binary at most [`MAX_BINARY`] and
//!   text at most [`MAX_TEXT`].

mod message;
mod session;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::extract::{Extension, Path, State, WebSocketUpgrade};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use wardenlens_core::camera::{CameraDirectory, CameraStatus};
use wardenlens_core::live::{ClientClass, LiveLimits, LiveSubscription};

use self::message::{MAX_BINARY, MAX_TEXT, Outbound, encode};
use self::session::Ends;
use super::{LiveSettings, Target, facts::Facts, open_subscription, resolve, retry_later};
use crate::auth::{Caller, Principal};
use crate::cameras::CameraPorts;
use crate::error::ErrorBody;
use crate::revalidation::{LookupStart, Revalidation};
use crate::slots::{Refusal, Slot, Slots};

/// The subprotocol the client must offer and the server selects (ADR 0008 section 5).
pub(crate) const SUBPROTOCOL: &str = "wardenlens.v1";

/// The inbound ceiling, as both `max_message_size` and `max_frame_size`: the client sends only
/// control frames, which are at most 125 bytes, so 4 KiB is generous and bounds every buffer.
const MAX_INBOUND: usize = 4 * 1024;
/// The read buffer.
const READ_BUFFER: usize = 4 * 1024;
/// `write_buffer_size`: the buffer the library fills before it writes (not the memory bound:
/// that is [`MAX_WRITE_BUFFER`]).
const WRITE_BUFFER: usize = 128 * 1024;
/// `max_write_buffer_size` = `MAX_SAMPLE_LEN` + 8 KiB = [`MAX_BINARY`] + 4 KiB (`B_ws` of ADR 0008
/// section 7, as amended by #304 round 2). Section 5 first said one `MAX_SAMPLE_LEN` + 4 KiB and
/// asked for the equal-size boundary to be checked against the library: the library refuses a
/// frame when `frame.len() + queued > max`, so a maximum message is refused at that value (the
/// frame header is at most 10 bytes, a queued pong at most 127). At this value a maximum message
/// and a queued pong fit and a second maximum message cannot queue; the test
/// `a_maximum_message_fits_the_write_buffer_and_a_second_cannot_queue` pins both to the byte. It
/// is this value, not [`WRITE_BUFFER`], that bounds what one slow reader pins.
pub(crate) const MAX_WRITE_BUFFER: usize = MAX_BINARY + 4 * 1024;

/// What a stream holds: the live slot and, for a `Remote` client, a slot of the remote pool.
/// Released together when the upgraded task ends.
struct Admitted(Vec<Slot>);

/// The caps a request is counted against, as (total, per principal) pairs: the live caps for
/// everyone, then, for a `Remote` client, the remote pool.
struct Caps {
    live: (usize, usize),
    remote: Option<(usize, usize)>,
}

impl Caps {
    fn of(limits: &LiveLimits, class: ClientClass) -> Self {
        let wide = |n: u32| usize::try_from(n).unwrap_or(usize::MAX);
        Self {
            live: (
                wide(limits.max_streams()),
                wide(limits.max_streams_per_principal()),
            ),
            remote: (class == ClientClass::Remote).then(|| {
                (
                    wide(limits.remote_streams()),
                    wide(limits.remote_streams_per_principal()),
                )
            }),
        }
    }
}

/// The one answer for the answers of every counter a request met (ADR 0008 section 6 rule 4 and
/// section 7): any per-principal refusal is `429`, else any global one is `503`.
fn verdict(answers: [Option<Refusal>; 2]) -> Option<Refusal> {
    if answers.contains(&Some(Refusal::PerPrincipal)) {
        Some(Refusal::PerPrincipal)
    } else if answers.contains(&Some(Refusal::Global)) {
        Some(Refusal::Global)
    } else {
        None
    }
}

/// Takes the slots of a stream by `class`, in the order of ADR 0008 section 6 rule 4: every
/// per-principal cap first (the remote pool's, then the live one: any is `429`), then the global
/// caps (remote, then live: any is `503`). A remote pool with no room at all (a total or a
/// per-principal share of zero) is closed: `503` whoever asks, never `429` (a retry cannot help).
/// The caps are all looked at before one is taken, so a refusal held nothing, not even for a
/// moment.
fn admit(
    settings: &LiveSettings,
    class: ClientClass,
    who: &Principal,
) -> Result<Admitted, Box<Response>> {
    let caps = Caps::of(&settings.inner.limits, class);
    if let Some((total, per)) = caps.remote
        && (total == 0 || per == 0)
    {
        return Err(Box::new(refused(Refusal::Global)));
    }
    let remote = &settings.inner.remote;
    let live = &settings.inner.slots;
    let look = |slots: &Slots, (total, per): (usize, usize)| slots.check(who, total, per).err();
    let answers = [
        caps.remote.and_then(|c| look(remote, c)),
        look(live, caps.live),
    ];
    if let Some(refusal) = verdict(answers) {
        return Err(Box::new(refused(refusal)));
    }
    // Looked at, now taken. Another request may have taken a share since: that is answered by
    // the counter's own refusal, and what was taken before it is dropped with `held`.
    let mut held = Vec::with_capacity(2);
    if let Some((total, per)) = caps.remote {
        held.push(
            remote
                .try_acquire(who.clone(), total, per)
                .map_err(|r| Box::new(refused(r)))?,
        );
    }
    held.push(
        live.try_acquire(who.clone(), caps.live.0, caps.live.1)
            .map_err(|r| Box::new(refused(r)))?,
    );
    Ok(Admitted(held))
}

fn refused(refusal: Refusal) -> Response {
    let status = match refusal {
        Refusal::PerPrincipal => StatusCode::TOO_MANY_REQUESTS,
        Refusal::Global => StatusCode::SERVICE_UNAVAILABLE,
    };
    retry_later(status)
}

/// Streams a camera's live video as fragmented MP4 over a WebSocket.
#[utoipa::path(
    get,
    path = "/api/v1/cameras/{id}/live/ws",
    params(
        ("id" = String, Path, description = "Camera id: a lowercase slug of at most 32 characters"),
        ("stream" = Option<String>, Query, description = "`main` or `sub`. Defaults to `sub`, or `main` when the camera has no sub stream; the `init` message says which."),
        ("mode" = Option<String>, Query, description = "`all` (every access unit, the default) or `keyframes`.")
    ),
    responses(
        (status = 101, description = "Switching protocols: the live video WebSocket, subprotocol `wardenlens.v1`, no compression. One text message `{\"v\":1,\"type\":\"init\",\"mime\":...,\"width\":W,\"height\":H,\"stream\":...,\"mode\":...}`, then one binary message with the init segment (`ftyp` and `moov`), then one binary message per fragment (a message is a fragment), then `{\"v\":1,\"type\":\"end\",\"reason\":\"restarted|lagged|source_lost|auth|shutdown\"}` and a close: `1013` after `lagged`, `1001` after `shutdown`, `4401` after `auth`, `1000` otherwise. The server pings every 20 s and closes `1001` after 10 s without a pong; the client sends only control frames (a data frame closes `1008`, a frame over 4 KiB `1009`). The text messages are described by `crates/wardenlens-api/live-ws.schema.json`, not by this document."),
        (status = 400, description = "Not a valid WebSocket upgrade request, the client did not offer `wardenlens.v1`, a malformed camera id, or an unknown or duplicate query key, an unknown value or a query over 256 bytes", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "A cookie upgrade without an allowed `Origin`, or a foreign `Origin`; or `password_change_required` (the session's user must change a generated password first)", body = ErrorBody),
        (status = 404, description = "No such camera, or an explicit `stream=sub` for a camera without a sub stream", body = ErrorBody),
        (status = 405, description = "`HEAD` and every method but `GET`", body = ErrorBody),
        (status = 422, description = "The stream cannot be served as live video: `codec_unsupported` or `b_frames_unsupported`", body = ErrorBody),
        (status = 429, description = "The principal already holds its share of live streams (or, for a remote client, of the remote pool); `Retry-After: 5`", body = ErrorBody),
        (status = 500, description = "The camera directory is unavailable, or the stream's `init` message cannot be sent", body = ErrorBody),
        (status = 503, description = "Live video is not configured, every live stream (or remote stream) the service allows is open, the source has no media yet, or the credential lookup did not answer in time; `Retry-After: 5`", body = ErrorBody)
    )
)]
pub(crate) async fn live_ws<D, C>(
    State(ports): State<Arc<CameraPorts<D, C>>>,
    Path(id): Path<String>,
    uri: Uri,
    Extension(caller): Extension<Caller>,
    facts: Facts,
    ws: WebSocketUpgrade,
) -> Response
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
{
    let ws = ws
        .protocols([SUBPROTOCOL])
        .read_buffer_size(READ_BUFFER)
        .write_buffer_size(WRITE_BUFFER)
        .max_write_buffer_size(MAX_WRITE_BUFFER)
        .max_message_size(MAX_INBOUND)
        .max_frame_size(MAX_INBOUND)
        .accept_unmasked_frames(false);
    // The client must offer the subprotocol (section 5): the library selects it when it does.
    if ws.selected_protocol().is_none() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let target = match resolve(&ports, &id, &uri).await {
        Ok(target) => target,
        Err(refusal) => return *refusal,
    };
    let Some(settings) = facts.settings else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Without a way to re-validate, a stream would never learn its credential was revoked: fail
    // closed, holding nothing, as for missing settings (and as the HTTP route does).
    let (Some(checker), Some(LookupStart(since))) = (facts.checker, facts.lookup_start) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let class = settings.client_class(facts.peer, &facts.headers);
    let admitted = match admit(&settings, class, &caller.principal()) {
        Ok(admitted) => admitted,
        Err(refusal) => return *refusal,
    };
    let sub = match open_subscription(&settings, &target, facts.started).await {
        Ok(sub) => sub,
        Err(refusal) => return *refusal,
    };
    let Target { stream, mode, .. } = target;
    // The `init` message is built here, before the upgrade, so a stream that cannot describe
    // itself within the text bound is refused (`500`) instead of upgraded and closed.
    let init = match encode(&Outbound::init(sub.init(), stream, mode)) {
        Ok(text) => text,
        Err(error) => {
            tracing::error!(%error, max = MAX_TEXT, "a live stream's init message cannot be sent");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let ends = Ends::of(
        init,
        &settings.inner.limits,
        settings.inner.shutdown.clone(),
    );
    // `L`, the layer's start of the credential lookup: the first check is due 30 s after it.
    let revalidation = Revalidation {
        since,
        credential: caller.credential(),
        checker,
    };
    ws.on_upgrade(move |socket| session::run(socket, sub, ends, admitted.0, revalidation))
}
