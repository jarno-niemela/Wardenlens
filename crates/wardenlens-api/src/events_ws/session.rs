//! One event socket's task: the connect sequence, the feed, the inbound rules, ping and pong and
//! the close codes (ADR 0007 section 9). The socket itself is behind [`Wire`], so the whole loop
//! runs in a test with a channel-backed fake and a paused clock, no socket and no HTTP.
//!
//! Every send is awaited alone under [`SEND_TIMEOUT`]; a send that does not finish, or fails,
//! drops the socket **without** a close frame (the peer is not reading: a close frame would only
//! queue behind the stuck data).
//!
//! **Seam for #490 (credential re-validation).** The 30 s re-validation (`4401` on a definite
//! revoke, `1011` after three failed periods) runs on its own task, never in this loop, and ends
//! the socket by sending into a channel this loop selects on, next to `shutdown` below. It is not
//! implemented here; the socket's [`Slot`](super::slots::Slot) carries the principal it needs.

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
use super::slots::Slot;

/// A send that does not complete in this long drops the socket (ADR 0007 section 9).
pub(super) const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// After our close frame, how long to wait for the peer's reply before dropping the socket.
pub(super) const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// The socket as the task uses it.
pub(super) trait Wire: Send {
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
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, wire.send(message)).await,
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
/// sends meanwhile (each message is at most 125 bytes, so this is bounded too).
async fn close<W: Wire>(wire: &mut W, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: Utf8Bytes::from_static(reason),
    };
    if !send(wire, Message::Close(Some(frame))).await {
        return;
    }
    let drain = async { while let Some(Ok(_)) = wire.recv().await {} };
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

/// The connect sequence: a snapshot never older than the connect, `hello`, the subscription and
/// the snapshot taken with it. `None` when the socket must be dropped.
async fn connect<W, D, C, T>(
    wire: &mut W,
    hub: &Hub<D, C, T>,
    epoch: String,
    settings: &EventSocketSettings,
) -> Option<broadcast::Receiver<Frame>>
where
    W: Wire,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    let _ = tokio::time::timeout(POLL_TIMEOUT, hub.poll_once()).await;
    let hello = Outbound::Hello {
        epoch,
        server_time: settings.clock.now().as_unix_millis(),
    };
    if !send_message(wire, &hello).await {
        return None;
    }
    let joined = hub.join(settings.feed_capacity);
    send_frames(wire, &joined.snapshot)
        .await
        .then_some(joined.feed)
}

/// A socket that missed messages: "replace what you hold with the snapshot that follows". The
/// socket is not closed and nothing is buffered on its behalf. `None` when it must be dropped.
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

/// Runs the socket until it ends. `slot` is held for the whole life of the task (the hand-off of
/// the cap into the upgraded socket); the connection permit lives in the upgraded IO itself (the
/// accept loop's guard, #344), so it is released when this task drops the socket.
pub(super) async fn run<W, D, C, T>(
    mut wire: W,
    hub: Arc<Hub<D, C, T>>,
    slot: Slot,
    epoch: String,
    settings: EventSocketSettings,
) where
    W: Wire,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    let _slot = slot;
    hub.ensure_poller();
    let Some(mut feed) = connect(&mut wire, &hub, epoch, &settings).await else {
        return;
    };
    let mut shutdown = settings.shutdown.clone();
    let start = Instant::now();
    let mut live = Liveness::new(PING_EVERY, PONG_WITHIN);
    loop {
        let due = start.checked_add(live.deadline()).unwrap_or(start);
        tokio::select! {
            biased;
            () = shutdown.fired() => {
                close(&mut wire, close_code::AWAY, "going away").await;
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
                    close(&mut wire, close_code::AWAY, "no pong").await;
                    return;
                }
            },
            received = feed.recv() => match received {
                Ok(frame) => {
                    if !send_text(&mut wire, &frame).await {
                        return;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    let Some(fresh) = resync(&mut wire, &hub, settings.feed_capacity).await else {
                        return;
                    };
                    feed = fresh;
                }
                Err(RecvError::Closed) => {
                    close(&mut wire, close_code::AWAY, "going away").await;
                    return;
                }
            },
            inbound = wire.recv() => match inbound {
                None => return,
                Some(Err(error)) => {
                    if let Some(code) = error_close(&error) {
                        close(&mut wire, code, "message too big").await;
                    }
                    return;
                }
                Some(Ok(message)) => match classify(&message) {
                    Inbound::Ignore => {}
                    Inbound::Pong => live.on_pong(),
                    Inbound::PeerClosed => {
                        // The library has queued the reply; reading once more flushes it.
                        let _ = tokio::time::timeout(CLOSE_WAIT, wire.recv()).await;
                        return;
                    }
                    Inbound::Close(code) => {
                        close(&mut wire, code, "policy violation").await;
                        return;
                    }
                },
            },
        }
    }
}
