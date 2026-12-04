//! The pump of one HTTP live stream (ADR 0008 section 4, rule R9) and the response body it feeds.
//!
//! One task owns the cap [`Slot`] and the [`LiveFeed`] (hence the hub
//! subscription). It selects on the body being dropped by the peer, the service stop, the stall
//! deadline and the next feed item, and writes each chunk through a one-slot channel.
//!
//! **The write timeout is measured on the chunk, not on the camera.** When a chunk is queued the
//! pump records `queued + write_timeout`; the deadline is checked whether or not the camera has
//! anything more to say (a silent camera must not extend it). At the deadline, a chunk the peer has
//! not taken (the channel still has no room) cuts the stream the only reliable way: the pump drops
//! the hub subscription (an ended cursor must not outlive the stall), aborts the **connection**
//! through the handle the accept loop put in the request (hyper stops polling a body that waits
//! for h2 capacity, so dropping a sender cannot end it), and keeps only the cap slot until the
//! connection is gone, so what the stalled stream pins is not released before the memory is.
//!
//! **What "taken" means, and what it cannot see (ticket #500).** A chunk is *taken* when hyper
//! takes it out of the one-slot channel, **not** when the peer accepts it: hyper's HTTP/1 write
//! buffer and its HTTP/2 send buffer absorb chunks without telling the pump. The deadline above
//! therefore catches a stalled reader only while hyper's buffers are full and the channel is not
//! (a live camera fills them within a few fragments). When the camera goes **silent** after the
//! last absorbed chunk, nothing the pump does can tell a stalled peer from a quiet camera, and
//! the pump must not cut a healthy quiet stream. Three bounds end that case, in this order:
//!
//! 1. the accept loop's **write stall** (ADR 0008 section 4, #344): a write pending for 10 s
//!    fails the connection, hyper drops the body, `tx.closed()` fires and the pump ends: this is
//!    what frees the slot when the stalled reader is the only thing wrong;
//! 2. the hub's **source stall** (`live.source_stall_secs`, default 10 s) ends the epoch, the
//!    pump queues the final `wlnd` box and the reserve wait of the end cuts the connection one
//!    write timeout later;
//! 3. the pump's own idle bound (`live.idle_media_secs`, default 60 s) plus that same wait.
//!
//! So the slot is never held longer than `idle_media + write_timeout` (about 65 s by default)
//! and, with the accept loop's write stall in place, about 10 s; it is not `write_timeout + 1 s`
//! when the camera is silent. ADR 0008 section 4 R9's `write_timeout + 1 s` holds for a camera
//! that keeps sending.
//!
//! **Stop.** The stop signal is watched while the pump waits for room (the send wait) and while
//! it waits for the final chunk to be taken (the reserve wait). A stop that finds a chunk waiting
//! for room abandons it, drops the subscription at once and sends `wlnd` 5 in its place under the
//! same deadline; a stop that finds a non-shutdown end queued and not taken cuts the connection
//! at once. A `wlnd` 5 is never raced against the stop it answers.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::time::Instant;

use axum::body::Bytes;
use http_body::{Body as HttpBody, Frame};
use tokio::sync::mpsc;
use wardenlens_core::live::{LiveEndReason, LiveSubscription};

use super::feed::{Feed, LiveFeed, wlnd};
use crate::ShutdownSignal;
use crate::connection::{ConnectionControl, MediaGuard};
use crate::revalidation::{Ended, Watch};
use crate::slots::Slot;

/// How long the pump waits for the accept loop to confirm a connection abort before it lets go
/// of its slot and subscription anyway. The accept loop hard-closes one second after an abort, so
/// this is a bound on a defect, not a timing the service relies on.
pub(super) const ENDED_GRACE: Duration = Duration::from_secs(5);

/// The response body: whatever the pump sends, then a clean end when the pump is done. There is
/// no length: an end without the final `wlnd` box counts as `source_lost` for the reader.
pub(super) struct LiveBody {
    rx: mpsc::Receiver<Bytes>,
    /// The connection's media-stream guard (ADR 0008 section 4): it lives in the body, so it is
    /// released when hyper drops the body, not when the handler returns. `None` for a request
    /// that carries no connection handle (a router driven without the accept loop).
    _media: Option<MediaGuard>,
}

impl LiveBody {
    pub(super) fn new(rx: mpsc::Receiver<Bytes>, media: Option<MediaGuard>) -> Self {
        Self { rx, _media: media }
    }
}

impl HttpBody for LiveBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        self.rx
            .poll_recv(cx)
            .map(|chunk| chunk.map(|c| Ok(Frame::data(c))))
    }
}

/// What the pump needs besides the feed and the channel.
pub(super) struct PumpEnds {
    pub(super) write_timeout: Duration,
    pub(super) shutdown: ShutdownSignal,
    pub(super) control: Option<ConnectionControl>,
    /// The credential re-validation of this stream (ADR 0008 section 6, #504).
    pub(super) watch: Watch,
}

/// `write` after now; a bound too large to represent is already over (fail closed).
fn after(write: Duration) -> Instant {
    Instant::now()
        .checked_add(write)
        .unwrap_or_else(Instant::now)
}

/// Resolves at `deadline`; never when there is none.
async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// How a wait for the peer ended.
enum Got<'a> {
    /// Room for one chunk.
    Room(mpsc::Permit<'a, Bytes>),
    /// The body was dropped: the peer is gone.
    Gone,
    /// `limit` came first.
    TimedOut,
    /// The stop signal fired first (only when it was watched).
    Stop,
    /// The credential re-validation ended the stream first (only while it was watched).
    Credential(Ended),
}

/// Resolves with the re-validation's verdict; never when it is not watched. A verdict is taken
/// once: the caller stops watching after it (a completed receiver must not be polled again).
async fn credential(watch: Option<&mut Watch>) -> Ended {
    match watch {
        Some(watch) => watch.ended().await,
        None => std::future::pending().await,
    }
}

/// Waits for room in `tx` until `limit`. The stop signal is raced only when `watch_stop`.
async fn room<'a>(
    tx: &'a mpsc::Sender<Bytes>,
    limit: Instant,
    shutdown: &mut ShutdownSignal,
    watch_stop: bool,
    watch: Option<&mut Watch>,
) -> Got<'a> {
    tokio::select! {
        biased;
        () = shutdown.fired(), if watch_stop => Got::Stop,
        ended = credential(watch) => Got::Credential(ended),
        r = tokio::time::timeout_at(limit, tx.reserve()) => match r {
            Ok(Ok(permit)) => Got::Room(permit),
            Ok(Err(_)) => Got::Gone,
            Err(_) => Got::TimedOut,
        },
    }
}

/// The next thing to write: a chunk, or the stream's end (`end` is `Some`, `bytes` its `wlnd`).
struct Outgoing {
    bytes: Bytes,
    end: Option<LiveEndReason>,
}

/// What the pump holds while one chunk waits for room.
struct Waiting<'a> {
    tx: &'a mpsc::Sender<Bytes>,
    shutdown: &'a mut ShutdownSignal,
    watch: &'a mut Option<Watch>,
    control: Option<&'a ConnectionControl>,
}

impl Waiting<'_> {
    /// Waits for room for `next` until `limit`. A stop or a revoke that finds it waiting
    /// abandons it, drops the subscription at once and puts the end it asks for in its place;
    /// a stalled peer or a third failed period cuts the connection. `None` ends the stream.
    async fn for_room<S: LiveSubscription>(
        &mut self,
        feed: &mut LiveFeed<S>,
        next: &mut Outgoing,
        limit: Instant,
    ) -> Option<mpsc::Permit<'_, Bytes>> {
        loop {
            let watch_stop = next.end != Some(LiveEndReason::Shutdown);
            // The re-validation is not raced against the end that answers the service stop.
            let watched = if watch_stop {
                self.watch.as_mut()
            } else {
                None
            };
            match room(self.tx, limit, self.shutdown, watch_stop, watched).await {
                Got::Room(permit) => return Some(permit),
                // The body was dropped: the peer went away.
                Got::Gone => return None,
                Got::TimedOut => {
                    cut(feed, self.control).await;
                    return None;
                }
                // The stop fired while this chunk waited for room: it is abandoned, the
                // subscription goes now, and the end the stop asks for takes its place.
                Got::Stop => Self::replace(feed, next, LiveEndReason::Shutdown),
                Got::Credential(ended) => {
                    *self.watch = None;
                    match ended {
                        Ended::Revoked => Self::replace(feed, next, LiveEndReason::Auth),
                        Ended::Failed => {
                            cut(feed, self.control).await;
                            return None;
                        }
                    }
                }
            }
        }
    }

    fn replace<S: LiveSubscription>(
        feed: &mut LiveFeed<S>,
        next: &mut Outgoing,
        reason: LiveEndReason,
    ) {
        let _ = feed.finish(reason);
        *next = Outgoing {
            bytes: wlnd(reason),
            end: Some(reason),
        };
    }
}

/// Feeds `tx` until the stream ends, the peer goes, or a chunk stalls; `slot` is dropped last.
pub(super) async fn pump<S: LiveSubscription>(
    mut feed: LiveFeed<S>,
    tx: mpsc::Sender<Bytes>,
    ends: PumpEnds,
    slot: Slot,
) {
    let PumpEnds {
        write_timeout,
        mut shutdown,
        control,
        watch,
    } = ends;
    // `None` once its verdict was taken (a receiver must not be polled after it completed) and
    // while the stream's own end is the answer to the service stop.
    let mut watch = Some(watch);
    // When the chunk last queued must have been taken; `None` once it was seen taken.
    let mut deadline: Option<Instant> = None;
    loop {
        let item = tokio::select! {
            // Biased: a body gone or a stop fired is the next thing the pump acts on, whatever
            // media is queued, and the stall deadline comes before more media.
            biased;
            () = tx.closed() => break,
            () = shutdown.fired() => feed.finish(LiveEndReason::Shutdown),
            // A definite revoke ends the stream with `wlnd` 4 (the peer must take it in time like
            // any chunk); a third failed period aborts the connection (ADR 0008 section 6).
            ended = credential(watch.as_mut()) => {
                watch = None;
                match ended {
                    Ended::Revoked => feed.finish(LiveEndReason::Auth),
                    Ended::Failed => {
                        cut(&mut feed, control.as_ref()).await;
                        break;
                    }
                }
            }
            () = until(deadline) => {
                if tx.capacity() == 0 {
                    cut(&mut feed, control.as_ref()).await;
                    break;
                }
                deadline = None;
                continue;
            }
            item = feed.next() => item,
        };
        let Some(item) = item else { break };
        let (bytes, end) = match item {
            Feed::Chunk(bytes) => (bytes, None),
            Feed::End(reason) => (wlnd(reason), Some(reason)),
        };
        // Room is waited for only until the previous chunk's deadline.
        let limit = deadline.unwrap_or_else(|| after(write_timeout));
        let mut next = Outgoing { bytes, end };
        let mut waiting = Waiting {
            tx: &tx,
            shutdown: &mut shutdown,
            watch: &mut watch,
            control: control.as_ref(),
        };
        let Some(permit) = waiting.for_room(&mut feed, &mut next, limit).await else {
            break;
        };
        permit.send(next.bytes);
        let queued = after(write_timeout);
        deadline = Some(queued);
        if let Some(reason) = next.end {
            // The end is a chunk like the others: the peer must take it in time too. A stop
            // while it waits cuts the connection, unless the end is the answer to that stop.
            let watch_stop = reason != LiveEndReason::Shutdown;
            match room(&tx, queued, &mut shutdown, watch_stop, None).await {
                Got::Room(_) | Got::Gone => {}
                Got::TimedOut | Got::Stop | Got::Credential(_) => {
                    cut(&mut feed, control.as_ref()).await;
                }
            }
            break;
        }
    }
    // `feed` (the subscription) and `tx` go before the slot, which is the cap the next request sees.
    drop(feed);
    drop(tx);
    drop(slot);
}

/// A chunk the peer did not take in time: release the hub cursor, abort the connection and wait
/// for it to be gone.
async fn cut<S: LiveSubscription>(feed: &mut LiveFeed<S>, control: Option<&ConnectionControl>) {
    // Ending the feed drops its subscription (a no-op when it already ended).
    let _ = feed.finish(LiveEndReason::SourceLost);
    let Some(control) = control else { return };
    control.abort();
    // Bounded: an accept loop that never reports the end must not hold the slot for ever.
    let _ended = tokio::time::timeout(ENDED_GRACE, control.ended()).await;
}
