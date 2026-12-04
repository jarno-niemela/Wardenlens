//! The transport-independent half of a live stream: the init segment first, then one chunk per
//! fragment, then one end (ADR 0008 section 4). The HTTP pump and, later, the WebSocket
//! transport (#304) drive the same [`LiveFeed`]; neither re-implements the order, the idle bound
//! or the release of the subscription.
//!
//! The subscription is **dropped at the first end** (a hub item `End`, the idle bound or a stop
//! request): an ended cursor keeps its hub slot until it is dropped, so the feed lets go of it
//! before the end is even delivered to a client that may be slow to take it.

use std::time::Duration;

use axum::body::Bytes;
use tokio::time::Instant;
use wardenlens_core::live::{LiveEndReason, LiveItem, LiveSubscription};

/// What the feed yields next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Feed {
    /// Bytes for the client: the init segment, then one fragment each.
    Chunk(Bytes),
    /// The stream is over and why; the feed yields nothing after this.
    End(LiveEndReason),
}

/// An init segment and fragments from one subscription.
pub(crate) struct LiveFeed<S> {
    /// `None` once the stream ended: the subscription (and its hub slot) is gone.
    sub: Option<S>,
    init: Option<Bytes>,
    idle: Duration,
    /// When the stream ends `source_lost` unless a fragment came: kept here, so cancelling a
    /// `next` (as the pump's `select!` does) never restarts the bound.
    deadline: Instant,
}

impl<S: LiveSubscription> LiveFeed<S> {
    /// A feed over `sub` that ends `source_lost` after `idle` without a fragment.
    pub(crate) fn new(sub: S, idle: Duration) -> Self {
        let init = sub.init().init_segment.clone();
        Self {
            sub: Some(sub),
            init: Some(init),
            idle,
            deadline: deadline_after(idle),
        }
    }

    /// The next chunk or the end; `None` after the end was yielded. Cancel-safe when the
    /// subscription's `next` is.
    pub(crate) async fn next(&mut self) -> Option<Feed> {
        if let Some(init) = self.init.take() {
            return Some(Feed::Chunk(init));
        }
        let sub = self.sub.as_mut()?;
        match tokio::time::timeout_at(self.deadline, sub.next()).await {
            Ok(LiveItem::Fragment(f)) => {
                self.deadline = deadline_after(self.idle);
                Some(Feed::Chunk(f.bytes))
            }
            Ok(LiveItem::End(reason)) => Some(self.end(reason)),
            // Nothing for `idle` (the same end as a source that went away), or an item added to the
            // non-exhaustive `LiveItem` later that this feed does not know: the stream ends
            // rather than guessing.
            Err(_) | Ok(_) => Some(self.end(LiveEndReason::SourceLost)),
        }
    }

    /// Ends the stream now for `reason`, releasing the subscription. `None` when it already ended.
    pub(crate) fn finish(&mut self, reason: LiveEndReason) -> Option<Feed> {
        self.sub.as_ref()?;
        Some(self.end(reason))
    }

    fn end(&mut self, reason: LiveEndReason) -> Feed {
        self.sub = None;
        self.init = None;
        Feed::End(reason)
    }
}

/// `idle` from now; a bound too large to represent ends the stream at once (fail closed).
fn deadline_after(idle: Duration) -> Instant {
    Instant::now()
        .checked_add(idle)
        .unwrap_or_else(Instant::now)
}

/// The final `wlnd` box of an HTTP live body: size 9, type `wlnd`, one byte, the end-reason code
/// (ADR 0008 section 4).
pub(crate) fn wlnd(reason: LiveEndReason) -> Bytes {
    Bytes::from(vec![0, 0, 0, 9, b'w', b'l', b'n', b'd', reason.code()])
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use wardenlens_core::live::{LiveFragment, LiveInit};

    use super::*;

    struct Sub {
        init: LiveInit,
        items: VecDeque<LiveItem>,
        dropped: Arc<AtomicBool>,
    }

    impl Drop for Sub {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    impl LiveSubscription for Sub {
        fn init(&self) -> &LiveInit {
            &self.init
        }

        async fn next(&mut self) -> LiveItem {
            match self.items.pop_front() {
                Some(i) => i,
                None => std::future::pending().await,
            }
        }
    }

    const IDLE: Duration = Duration::from_secs(60);

    fn feed(items: Vec<LiveItem>) -> (LiveFeed<Sub>, Arc<AtomicBool>) {
        let dropped = Arc::new(AtomicBool::new(false));
        let sub = Sub {
            init: LiveInit::new("video/mp4".into(), Bytes::from_static(b"INIT"), 1, 1),
            items: items.into(),
            dropped: Arc::clone(&dropped),
        };
        (LiveFeed::new(sub, IDLE), dropped)
    }

    fn frag(tag: &'static [u8]) -> LiveItem {
        LiveItem::Fragment(LiveFragment::new(1, 0, 1, true, Bytes::from_static(tag)))
    }

    #[tokio::test(start_paused = true)]
    async fn init_then_fragments_then_one_end_and_then_nothing() {
        let (mut f, dropped) = feed(vec![
            frag(b"A"),
            frag(b"B"),
            LiveItem::End(LiveEndReason::Lagged),
        ]);
        let chunk = |b: &'static [u8]| Some(Feed::Chunk(Bytes::from_static(b)));
        assert_eq!(f.next().await, chunk(b"INIT"));
        assert_eq!(f.next().await, chunk(b"A"));
        assert_eq!(f.next().await, chunk(b"B"));
        assert!(!dropped.load(Ordering::SeqCst), "released before the end");
        assert_eq!(f.next().await, Some(Feed::End(LiveEndReason::Lagged)));
        assert!(dropped.load(Ordering::SeqCst), "not released at the end");
        assert_eq!(f.next().await, None);
        assert_eq!(f.finish(LiveEndReason::Shutdown), None);
    }

    #[tokio::test(start_paused = true)]
    async fn the_idle_bound_is_exactly_the_configured_one() {
        let (mut f, dropped) = feed(vec![]);
        assert!(matches!(f.next().await, Some(Feed::Chunk(_))));
        let early =
            tokio::time::timeout(IDLE.saturating_sub(Duration::from_millis(1)), f.next()).await;
        assert!(early.is_err(), "ended before the idle bound");
        assert!(!dropped.load(Ordering::SeqCst));
        let end = tokio::time::timeout(Duration::from_millis(2), f.next()).await;
        assert_eq!(end, Ok(Some(Feed::End(LiveEndReason::SourceLost))));
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn a_fragment_restarts_the_idle_bound() {
        let (mut f, _) = feed(vec![frag(b"A")]);
        assert!(matches!(f.next().await, Some(Feed::Chunk(_))));
        tokio::time::sleep(IDLE.saturating_sub(Duration::from_millis(1))).await;
        assert!(matches!(f.next().await, Some(Feed::Chunk(_))));
        let early =
            tokio::time::timeout(IDLE.saturating_sub(Duration::from_millis(1)), f.next()).await;
        assert!(early.is_err(), "the bound did not restart at the fragment");
    }

    #[tokio::test(start_paused = true)]
    async fn finish_ends_before_the_init_was_taken_and_releases() {
        let (mut f, dropped) = feed(vec![frag(b"A")]);
        assert_eq!(
            f.finish(LiveEndReason::Shutdown),
            Some(Feed::End(LiveEndReason::Shutdown))
        );
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(f.next().await, None);
    }

    #[test]
    fn wlnd_is_nine_bytes_with_the_code_of_every_reason() {
        for (reason, code) in [
            (LiveEndReason::Restarted, 1u8),
            (LiveEndReason::Lagged, 2),
            (LiveEndReason::SourceLost, 3),
            (LiveEndReason::Auth, 4),
            (LiveEndReason::Shutdown, 5),
        ] {
            assert_eq!(
                wlnd(reason).as_ref(),
                &[0, 0, 0, 9, b'w', b'l', b'n', b'd', code]
            );
        }
    }
}
