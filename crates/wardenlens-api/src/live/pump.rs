//! The pump of one HTTP live stream (ADR 0008 section 4, rule R9) and the response body it feeds.
//!
//! One task owns the cap [`Slot`](super::slots::Slot) and the [`LiveFeed`] (hence the hub
//! subscription). It selects on the body being dropped by the peer, the service stop and the next
//! feed item, and writes each chunk through a one-slot channel under the write timeout. A chunk
//! the peer does not take in time cuts the stream the only reliable way: it aborts the
//! **connection** through the handle the accept loop put in the request (hyper stops polling a
//! body that waits for h2 capacity, so dropping a sender cannot end it), and keeps the slot and
//! the subscription until the connection is gone, so what the stalled stream pins is not
//! released before the memory is.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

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

/// Feeds `tx` until the stream ends, the peer goes, or a write stalls; `slot` is dropped last.
pub(super) async fn pump<S: LiveSubscription>(
    mut feed: LiveFeed<S>,
    tx: mpsc::Sender<Bytes>,
    mut ends: PumpEnds,
    slot: Slot,
) {
    loop {
        let item = tokio::select! {
            () = tx.closed() => break,
            () = ends.shutdown.fired() => feed.finish(LiveEndReason::Shutdown),
            item = feed.next() => item,
        };
        let Some(item) = item else { break };
        // The end is written like any chunk; the feed yields nothing after it, so the loop ends.
        let bytes = match item {
            Feed::Chunk(bytes) => bytes,
            Feed::End(reason) => wlnd(reason),
        };
        match tokio::time::timeout(ends.write_timeout, tx.send(bytes)).await {
            Ok(Ok(())) => {}
            // The body was dropped: the peer went away.
            Ok(Err(_)) => break,
            Err(_) => {
                stalled(ends.control.as_ref()).await;
                break;
            }
        }
    }
    // `feed` (the subscription) and `tx` go before the slot, which is the cap the next request sees.
    drop(feed);
    drop(tx);
    drop(slot);
}

/// A write that the peer did not take in time: abort the connection and wait for it to be gone.
async fn stalled(control: Option<&ConnectionControl>) {
    let Some(control) = control else { return };
    control.abort();
    // Bounded: an accept loop that never reports the end must not hold the slot for ever.
    let _ended = tokio::time::timeout(ENDED_GRACE, control.ended()).await;
}
