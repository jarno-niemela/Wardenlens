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
use super::slots::Slot;
use crate::ShutdownSignal;
use crate::connection::ConnectionControl;

/// How long the pump waits for the accept loop to confirm a connection abort before it lets go
/// of its slot and subscription anyway. The accept loop hard-closes one second after an abort, so
/// this is a bound on a defect, not a timing the service relies on.
pub(super) const ENDED_GRACE: Duration = Duration::from_secs(5);

/// The response body: whatever the pump sends, then a clean end when the pump is done. There is
/// no length: an end without the final `wlnd` box counts as `source_lost` for the reader.
pub(super) struct LiveBody {
    rx: mpsc::Receiver<Bytes>,
}

impl LiveBody {
    pub(super) fn new(rx: mpsc::Receiver<Bytes>) -> Self {
        Self { rx }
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

/// Feeds `tx` until the stream ends, the peer goes, or a chunk stalls; `slot` is dropped last.
pub(super) async fn pump<S: LiveSubscription>(
    mut feed: LiveFeed<S>,
    tx: mpsc::Sender<Bytes>,
    mut ends: PumpEnds,
    slot: Slot,
) {
    // When the chunk last queued must have been taken; `None` once it was seen taken.
    let mut deadline: Option<Instant> = None;
    loop {
        let item = tokio::select! {
            // Biased: a body gone or a stop fired is the next thing the pump acts on, whatever
            // media is queued, and the stall deadline comes before more media.
            biased;
            () = tx.closed() => break,
            () = ends.shutdown.fired() => feed.finish(LiveEndReason::Shutdown),
            () = until(deadline) => {
                if tx.capacity() == 0 {
                    cut(&mut feed, ends.control.as_ref()).await;
                    break;
                }
                deadline = None;
                continue;
            }
            item = feed.next() => item,
        };
        let Some(item) = item else { break };
        let (bytes, last) = match item {
            Feed::Chunk(bytes) => (bytes, false),
            Feed::End(reason) => (wlnd(reason), true),
        };
        // Room is waited for only until the previous chunk's deadline.
        let limit = deadline.unwrap_or_else(|| after(ends.write_timeout));
        match tokio::time::timeout_at(limit, tx.send(bytes)).await {
            Ok(Ok(())) => {}
            // The body was dropped: the peer went away.
            Ok(Err(_)) => break,
            Err(_) => {
                cut(&mut feed, ends.control.as_ref()).await;
                break;
            }
        }
        let queued = after(ends.write_timeout);
        deadline = Some(queued);
        if last {
            // The end is a chunk like the others: the peer must take it in time too.
            if tokio::time::timeout_at(queued, tx.reserve()).await.is_err() {
                cut(&mut feed, ends.control.as_ref()).await;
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
