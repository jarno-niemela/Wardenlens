//! One event socket's task: the connect sequence, the feed, the inbound rules, ping and pong and
//! the close codes (ADR 0007 section 9). The socket itself is behind [`Wire`], so the whole loop
//! runs in a test with a channel-backed fake and a paused clock, no socket and no HTTP.
//!
//! Every send is awaited alone under [`SEND_TIMEOUT`]; a send that does not finish, or fails,
//! drops the socket **without** a close frame (the peer is not reading: a close frame would only
//! queue behind the stuck data).
//!
//! **Credential re-validation (#490).** The 30 s re-validation runs on a task of its own
//! ([`revalidate`]), never in this loop, and ends the socket by sending into a channel this loop
//! selects on next to `shutdown` ([`stopped`]): `4401` on a definite revoke, `1011` after three
//! failed periods. The loop holds the task's [`Watch`]; dropping it (the socket ended) stops the
//! task.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, close_code};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;
use wardenlens_core::camera::{CameraDirectory, CameraStatus};
use wardenlens_core::storage::StorageStatus;

use super::EventSocketSettings;
use super::frame::{Inbound, classify, error_close};
use super::hub::{Frame, Hub, POLL_TIMEOUT};
use super::liveness::{Action, Liveness, PING_EVERY, PONG_WITHIN};
use super::message::{Outbound, ResyncReason, encode};
use super::shutdown::ShutdownSignal;
use super::slots::Slot;
use crate::revalidation::{self, Ended, Revalidation, Watch};

/// A send that does not complete in this long drops the socket (ADR 0007 section 9).
pub(super) const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// After our close frame, how long to wait for the peer's reply before dropping the socket.
pub(super) const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// The socket as the task uses it.
pub(crate) trait Wire: Send {
    /// The next message; `None` when the peer is gone.
    fn recv(&mut self) -> impl Future<Output = Option<Result<Message, axum::Error>>> + Send;
    /// Writes and flushes one message.
    fn send(&mut self, message: Message) -> impl Future<Output = Result<(), axum::Error>> + Send;
}

impl Wire for WebSocket {
    fn recv(&mut self) -> impl Future<Output = Option<Result<Message, axum::Error>>> + Send {
        WebSocket::recv(self)
    }

    fn send(&mut self, message: Message) -> impl Future<Output = Result<(), axum::Error>> + Send {
        WebSocket::send(self, message)
    }
}

/// A send under the timeout; `false` means the socket must be dropped now.
async fn send<W: Wire>(wire: &mut W, message: Message) -> bool {
    send_within(wire, message, SEND_TIMEOUT).await
}

/// A send under `limit`: the event socket's [`SEND_TIMEOUT`], or the live socket's
/// `live.write_timeout_secs` (ticket #304). `false` means the socket must be dropped now, with
/// no close frame.
pub(crate) async fn send_within<W: Wire>(wire: &mut W, message: Message, limit: Duration) -> bool {
    matches!(
        tokio::time::timeout(limit, wire.send(message)).await,
        Ok(Ok(()))
    )
}

async fn send_text<W: Wire>(wire: &mut W, text: &str) -> bool {
    send(wire, Message::Text(Utf8Bytes::from(text))).await
}

/// Encodes and sends one message; a message that cannot be encoded ends the socket with `1011`.
async fn send_message<W: Wire>(wire: &mut W, message: &Outbound) -> bool {
    match encode(message) {
        Ok(text) => send_text(wire, &text).await,
        Err(error) => {
            tracing::error!(%error, "an event socket message could not be encoded");
            close(wire, close_code::ERROR, "internal error").await;
            false
        }
    }
}

/// Sends a close frame and waits (bounded) for the peer's reply, discarding anything else it
/// sends meanwhile (each message is at most as large as the library's inbound ceiling, so this
/// is bounded too).
async fn close<W: Wire>(wire: &mut W, code: u16, reason: &'static str) {
    close_within(wire, code, reason, SEND_TIMEOUT).await;
}

/// [`close`] with the close frame's own send bounded by `limit` (the live socket's
/// `live.write_timeout_secs`, ticket #304).
pub(crate) async fn close_within<W: Wire>(
    wire: &mut W,
    code: u16,
    reason: &'static str,
    limit: Duration,
) {
    let frame = CloseFrame {
        code,
        reason: Utf8Bytes::from_static(reason),
    };
    if !send_within(wire, Message::Close(Some(frame)), limit).await {
        return;
    }
    let drain = async { while let Some(Ok(_)) = wire.recv().await {} };
    // ERR-4: the wait ending by timeout is the expected outcome for a peer that does not answer
    // our close; there is nothing to report and nothing to retry, the socket is dropped next.
    let _ = tokio::time::timeout(CLOSE_WAIT, drain).await;
}

/// Sends every frame of a snapshot; `false` when the socket must be dropped.
async fn send_frames<W: Wire>(wire: &mut W, frames: &[Frame]) -> bool {
    for frame in frames {
        if !send_text(wire, frame).await {
            return false;
        }
    }
    true
}

/// The connect sequence: a poll so the snapshot is never older than the connect, `hello`, the
/// subscription and the snapshot taken with it, then the poller (if no socket kept it running).
/// `None` when the socket must be dropped.
///
/// If the poll does not finish within [`POLL_TIMEOUT`] times three (each port has its own bound
/// inside the poll, so one poll takes at most twice that; the rest is waiting for a poll already
/// running) it is logged (sampled) and the
/// snapshot falls back to the hub's last completed poll: possibly a little old, never wrong
/// about what it says, and the live changes that follow correct it.
async fn connect<W, D, C, T>(
    wire: &mut W,
    hub: &Arc<Hub<D, C, T>>,
    epoch: String,
    settings: &EventSocketSettings,
) -> Option<broadcast::Receiver<Frame>>
where
    W: Wire,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    if tokio::time::timeout(POLL_TIMEOUT.saturating_mul(3), hub.poll_once())
        .await
        .is_err()
    {
        hub.connect_poll_timed_out();
    }
    let hello = Outbound::Hello {
        epoch,
        server_time: settings.clock.now().as_unix_millis(),
    };
    if !send_message(wire, &hello).await {
        return None;
    }
    let joined = hub.join(settings.feed_capacity);
    // After the join: the poller stops when nobody is subscribed, so a subscriber must exist.
    hub.ensure_poller(settings.shutdown.clone());
    send_frames(wire, &joined.snapshot)
        .await
        .then_some(joined.feed)
}

/// A socket that missed messages: "replace your whole view with the full connect snapshot that
/// follows" (socket-wide: every kind of message the socket carries). The socket is not closed and
/// nothing is buffered on its behalf. `None` when it must be dropped.
async fn resync<W, D, C, T>(
    wire: &mut W,
    hub: &Hub<D, C, T>,
    capacity: usize,
) -> Option<broadcast::Receiver<Frame>>
where
    W: Wire,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    let resync = Outbound::Resync {
        reason: ResyncReason::Lagged,
    };
    if !send_message(wire, &resync).await {
        return None;
    }
    let joined = hub.join(capacity);
    send_frames(wire, &joined.snapshot)
        .await
        .then_some(joined.feed)
}

/// Whether the socket goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Continue,
    Ended,
}

/// Acts on one result of `recv`: a control frame, a data frame (closed), a library error (closed
/// `1009` for a size error, else just dropped) or the end of the stream. Each close frame is sent
/// under `limit`: the event socket's [`SEND_TIMEOUT`], the live socket's `live.write_timeout_secs`.
pub(crate) async fn on_inbound<W: Wire>(
    wire: &mut W,
    live: &mut Liveness,
    inbound: Option<Result<Message, axum::Error>>,
    limit: Duration,
) -> Flow {
    match inbound {
        None => Flow::Ended,
        Some(Err(error)) => {
            if let Some(code) = error_close(&error) {
                close_within(wire, code, "message too big", limit).await;
            }
            Flow::Ended
        }
        Some(Ok(message)) => match classify(&message) {
            Inbound::Ignore => Flow::Continue,
            Inbound::Pong => {
                live.on_pong();
                Flow::Continue
            }
            Inbound::PeerClosed => {
                // The library has queued the reply; reading once more flushes it. ERR-4: the
                // read timing out just means the peer sent nothing more; the socket ends anyway.
                // The wait is the close wait, and never longer than the caller's own send bound
                // (the live socket's `live.write_timeout_secs`; the event socket passes 5 s).
                let _ = tokio::time::timeout(limit.min(CLOSE_WAIT), wire.recv()).await;
                Flow::Ended
            }
            Inbound::Close(code) => {
                close_within(wire, code, "policy violation", limit).await;
                Flow::Ended
            }
        },
    }
}

/// The most messages read in one [`drain_ready`].
const DRAIN_LIMIT: usize = 32;

/// Reads what the peer has already sent, without waiting for more, and acts on it. Returns
/// whether the socket goes on and whether a pong was among it. This runs before a missed pong
/// closes the socket: a pong that arrived while a slow send was finishing must count.
pub(crate) async fn drain_ready<W: Wire>(
    wire: &mut W,
    live: &mut Liveness,
    limit: Duration,
) -> (Flow, bool) {
    let mut answered = false;
    for _ in 0..DRAIN_LIMIT {
        // A zero timeout polls `recv` once: ready input is taken, an idle socket gives `Err`.
        let Ok(inbound) = tokio::time::timeout(Duration::ZERO, wire.recv()).await else {
            break;
        };
        answered |= matches!(&inbound, Some(Ok(m)) if classify(m) == Inbound::Pong);
        if on_inbound(wire, live, inbound, limit).await == Flow::Ended {
            return (Flow::Ended, answered);
        }
    }
    (Flow::Continue, answered)
}

/// Runs the socket until it ends. `slot` is held for the whole life of the task (the hand-off of
/// the cap into the upgraded socket); the connection permit lives in the upgraded IO itself (the
/// accept loop's guard, #344), so it is released when this task drops the socket. A stop request
/// is watched at every await of the connect sequence and of a resync, not only in the loop.
pub(super) async fn run<W, D, C, T>(
    mut wire: W,
    hub: Arc<Hub<D, C, T>>,
    slot: Slot,
    epoch: String,
    settings: EventSocketSettings,
    revalidation: Revalidation,
) where
    W: Wire,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    let _slot = slot;
    // The re-validation's ticks count from `L`, the layer's `LookupStart` (carried in
    // `revalidation`). Its task is stopped when this one ends (the `Watch` is dropped).
    let mut watch = revalidation::spawn(revalidation);
    let mut shutdown = settings.shutdown.clone();
    let connected = tokio::select! {
        biased;
        stop = stopped(&mut shutdown, &mut watch) => Err(stop),
        c = connect(&mut wire, &hub, epoch, &settings) => match c {
            Some(feed) => Ok(feed),
            None => return,
        },
    };
    let mut feed = match connected {
        Ok(feed) => feed,
        Err(stop) => {
            stop.close(&mut wire).await;
            return;
        }
    };
    let start = Instant::now();
    let mut live = Liveness::new(PING_EVERY, PONG_WITHIN);
    loop {
        let due = start.checked_add(live.deadline()).unwrap_or(start);
        tokio::select! {
            biased;
            stop = stopped(&mut shutdown, &mut watch) => {
                stop.close(&mut wire).await;
                return;
            }
            () = tokio::time::sleep_until(due) => match live.on_time(start.elapsed()) {
                Action::Nothing => {}
                Action::SendPing => {
                    if !send(&mut wire, Message::Ping(axum::body::Bytes::new())).await {
                        return;
                    }
                }
                Action::Close => {
                    let (flow, answered) = drain_ready(&mut wire, &mut live, SEND_TIMEOUT).await;
                    if flow == Flow::Ended {
                        return;
                    }
                    if !answered {
                        close(&mut wire, close_code::AWAY, "no pong").await;
                        return;
                    }
                }
            },
            received = feed.recv() => match received {
                Ok(frame) => {
                    if !send_text(&mut wire, &frame).await {
                        return;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    let fresh = tokio::select! {
                        biased;
                        stop = stopped(&mut shutdown, &mut watch) => {
                            stop.close(&mut wire).await;
                            return;
                        }
                        f = resync(&mut wire, &hub, settings.feed_capacity) => f,
                    };
                    let Some(fresh) = fresh else { return };
                    feed = fresh;
                }
                Err(RecvError::Closed) => {
                    close(&mut wire, close_code::AWAY, "going away").await;
                    return;
                }
            },
            inbound = wire.recv() => {
                if on_inbound(&mut wire, &mut live, inbound, SEND_TIMEOUT).await == Flow::Ended {
                    return;
                }
            },
        }
    }
}

/// Why the task must close the socket from outside the loop: the service is stopping (`1001`), or
/// the credential re-validation ended it (`4401` or `1011`, [`Ended`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Shutdown,
    Credential(Ended),
}

impl Stop {
    async fn close<W: Wire>(self, wire: &mut W) {
        match self {
            Self::Shutdown => close(wire, close_code::AWAY, "going away").await,
            Self::Credential(ended) => close(wire, ended.code(), ended.reason()).await,
        }
    }
}

/// Resolves at the first of the stop request and the re-validation's verdict; the stop request
/// wins a tie. Cancel safe: both halves are.
async fn stopped(shutdown: &mut ShutdownSignal, watch: &mut Watch) -> Stop {
    tokio::select! {
        biased;
        () = shutdown.fired() => Stop::Shutdown,
        ended = watch.ended() => Stop::Credential(ended),
    }
}
