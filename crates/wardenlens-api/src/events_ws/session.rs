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
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use wardenlens_core::camera::{CameraDirectory, CameraStatus};
use wardenlens_core::storage::StorageStatus;

use super::EventSocketSettings;
use super::frame::{Inbound, classify, error_close};
use super::hub::{Frame, Hub, POLL_TIMEOUT};
use super::liveness::{Action, Liveness, PING_EVERY, PONG_WITHIN};
use super::message::{ChangeDto, Outbound, ResyncReason, encode};
use super::shutdown::ShutdownSignal;
use super::slots::Slot;
use crate::events::{DynFeed, EventDto};
use crate::revalidation::{self, Ended, Revalidation, Watch};
use wardenlens_core::events::{Change, FeedError, Transition};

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

/// The most events in one `snapshot` message: a worst-case event is under 400 bytes, so a part is
/// under 4 KiB (a test builds the worst case).
pub(super) const SNAPSHOT_PART: usize = 10;

/// What a socket listens to: the hub's feed and, when the router has an events port, the
/// engine's.
struct Feeds {
    hub: broadcast::Receiver<Frame>,
    events: Option<EventStream>,
}

/// Transitions the forwarding task may hold ahead of the session. Small on purpose: past it the
/// task waits, the feed's own buffer fills and it reports `Lagged`, which is what `resync` is for.
pub(super) const EVENT_BUFFER: usize = 1;

/// The events feed behind a forwarding task.
///
/// [`EventFeed::recv`] is not required to be cancel safe (it may take a lock or run a lookup after
/// it has dequeued a transition), and the session's `select!` drops whatever receive is in flight
/// whenever another branch wins. So the receive is never in the `select!`: a task owns the feed and
/// calls `recv` to completion, passing each result (a transition, `Lagged`, `Closed`) in order
/// through a bounded channel, whose receive is cancel safe. The task ends after `Closed`, when the
/// session is gone or when this is dropped (it aborts the task, dropping the feed).
pub(super) struct EventStream {
    rx: mpsc::Receiver<Result<Transition, FeedError>>,
    task: JoinHandle<()>,
}

impl EventStream {
    pub(super) fn spawn(mut feed: Box<dyn DynFeed>) -> Self {
        let (tx, rx) = mpsc::channel(EVENT_BUFFER);
        let task = tokio::spawn(async move {
            loop {
                let received = feed.recv().await;
                // `Lagged` goes on after the gap; anything else ends the feed.
                let last = !matches!(received, Ok(_) | Err(FeedError::Lagged(_)));
                if tx.send(received).await.is_err() || last {
                    return;
                }
            }
        });
        Self { rx, task }
    }

    /// The next result of the feed; cancel safe. A task that ended without a result is a closed
    /// feed.
    pub(super) async fn recv(&mut self) -> Result<Transition, FeedError> {
        self.rx.recv().await.unwrap_or(Err(FeedError::Closed))
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The `snapshot` messages of the open events as of `seq`: parts of at most [`SNAPSHOT_PART`], with
/// `more` on all but the last; an empty open set is one empty part (the client needs the `seq`).
pub(super) fn snapshot_parts(
    seq: u64,
    open: &[Arc<wardenlens_core::events::Event>],
) -> Vec<Outbound> {
    let dtos: Vec<EventDto> = open.iter().map(|e| EventDto::from_event(e)).collect();
    if dtos.is_empty() {
        return vec![Outbound::Snapshot {
            seq,
            events: Vec::new(),
            more: false,
        }];
    }
    let parts: Vec<&[EventDto]> = dtos.chunks(SNAPSHOT_PART).collect();
    let last = parts.len().saturating_sub(1);
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| Outbound::Snapshot {
            seq,
            events: part.to_vec(),
            more: i != last,
        })
        .collect()
}

/// The wire message of one transition. A late verdict is `updated` for a closed event (ADR 0017
/// section 8): the word says what happened, `ended_at` whether the event is open.
pub(super) fn event_message(t: &wardenlens_core::events::Transition) -> Outbound {
    Outbound::Event {
        seq: t.seq,
        change: match t.change {
            Change::Opened => ChangeDto::Opened,
            Change::Closed => ChangeDto::Closed,
            // `Change` is non-exhaustive: `updated` is the nearest honest word for a later one.
            _ => ChangeDto::Updated,
        },
        event: EventDto::from_event(&t.event),
    }
}

/// Subscribes to the events port, if the router has one, and sends the open set as `snapshot`.
/// The subscription and the snapshot come from one port call, so no transition falls between
/// them. `Err` means the socket must be dropped.
async fn join_events<W: Wire>(
    wire: &mut W,
    settings: &EventSocketSettings,
) -> Result<Option<EventStream>, ()> {
    let Some(events) = &settings.events else {
        return Ok(None);
    };
    let joined = events.port.subscribe();
    for part in snapshot_parts(joined.seq, &joined.open) {
        if !send_message(wire, &part).await {
            return Err(());
        }
    }
    Ok(Some(EventStream::spawn(joined.feed)))
}

/// The connect sequence: a poll so the snapshot is never older than the connect, `hello`, the
/// subscription and the snapshot taken with it, then the poller (if no socket kept it running),
/// then the events subscription and its snapshot. `None` when the socket must be dropped.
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
) -> Option<Feeds>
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
    if !send_frames(wire, &joined.snapshot).await {
        return None;
    }
    let events = join_events(wire, settings).await.ok()?;
    Some(Feeds {
        hub: joined.feed,
        events,
    })
}

/// A socket that missed messages: "replace your whole view with the full connect snapshot that
/// follows" (socket-wide: every kind of message the socket carries). The socket is not closed and
/// nothing is buffered on its behalf. `None` when it must be dropped.
async fn resync<W, D, C, T>(
    wire: &mut W,
    hub: &Hub<D, C, T>,
    settings: &EventSocketSettings,
) -> Option<Feeds>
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
    let joined = hub.join(settings.feed_capacity);
    if !send_frames(wire, &joined.snapshot).await {
        return None;
    }
    let events = join_events(wire, settings).await.ok()?;
    Some(Feeds {
        hub: joined.feed,
        events,
    })
}

/// What arrived on one of the socket's feeds.
enum Arrived {
    /// A `camera_health` or `storage_alert` message, already encoded.
    Frame(Frame),
    /// A transition of the events feed.
    Transition(Transition),
    /// A feed overran: the socket missed messages and must `resync`.
    Lagged,
    /// A feed ended: the service is stopping.
    Closed,
}

/// The next thing on either feed. Cancel safe: the hub's receive and the events stream's are.
async fn next_feed(feeds: &mut Feeds) -> Arrived {
    tokio::select! {
        received = feeds.hub.recv() => match received {
            Ok(frame) => Arrived::Frame(frame),
            Err(RecvError::Lagged(_)) => Arrived::Lagged,
            Err(RecvError::Closed) => Arrived::Closed,
        },
        transition = next_event(&mut feeds.events) => match transition {
            Ok(t) => Arrived::Transition(t),
            Err(FeedError::Lagged(_)) => Arrived::Lagged,
            // `FeedError` is non-exhaustive: `Closed`, and anything added later, ends the socket.
            Err(_) => Arrived::Closed,
        },
    }
}

/// The next transition of the events feed; never resolves when the socket has none.
async fn next_event(events: &mut Option<EventStream>) -> Result<Transition, FeedError> {
    match events {
        Some(stream) => stream.recv().await,
        None => std::future::pending().await,
    }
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
    let mut feeds = match connected {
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
            arrived = next_feed(&mut feeds) => match arrived {
                Arrived::Frame(frame) => {
                    if !send_text(&mut wire, &frame).await {
                        return;
                    }
                }
                Arrived::Transition(t) => {
                    if !send_message(&mut wire, &event_message(&t)).await {
                        return;
                    }
                }
                Arrived::Lagged => {
                    let Some(fresh) =
                        resynced(&mut wire, &hub, &settings, &mut shutdown, &mut watch).await
                    else {
                        return;
                    };
                    feeds = fresh;
                }
                Arrived::Closed => {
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

/// [`resync`] with a stop request watched at every await. `None` when the socket is over (already
/// closed here if it was a stop).
async fn resynced<W, D, C, T>(
    wire: &mut W,
    hub: &Hub<D, C, T>,
    settings: &EventSocketSettings,
    shutdown: &mut ShutdownSignal,
    watch: &mut Watch,
) -> Option<Feeds>
where
    W: Wire,
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    T: StorageStatus + Send + Sync + 'static,
{
    let fresh = tokio::select! {
        biased;
        stop = stopped(shutdown, watch) => Err(stop),
        f = resync(wire, hub, settings) => Ok(f),
    };
    match fresh {
        Ok(f) => f,
        Err(stop) => {
            stop.close(wire).await;
            None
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
