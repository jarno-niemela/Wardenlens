//! A user says that an event is no false alarm (ADR 0017 sections 8 and 12, ticket #841).
//!
//! **The store comes first**, so no page shows a change that the store does not have, and success means "stored":
//!
//! 1. Every write of the event that is queued or under way ends. Before that the row may be missing, or older than the event.
//! 2. The store makes the row real. From here on no write, prune or start hides the event again.
//! 3. The engine hears of it, in the queue of the judges, and tells every subscriber. A verdict of the judge that the engine takes
//!    between 2 and 3 can reach the pages, but not the store, and 3 corrects it there.
//!
//! The user waits at most [`LIMIT`]. If step 2 has not begun by then it never does (`Unavailable`); if it has begun, the answer is
//! `NotKnownYet`. The steps run in a task of their own: a client that goes away, or that has waited too long, does not come between
//! the store and the engine.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use wardenlens_core::events::{Event, EventId, EventReview, ReviewError, Verdict};

use super::judges::FromJudge;
use super::{Hub, Ports, after};
use crate::wiring::index::{EventStoreError, SharedIndex};

/// The longest a user waits for an answer (ADR 0017 section 8).
pub(super) const LIMIT: Duration = Duration::from_secs(5);

/// The one statement of the store that this needs.
pub(super) trait MakeReal {
    /// Makes a `motion` event real. The event as it is stored then; `None` if there is none with this id.
    fn make_event_real(
        &self,
        id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventStoreError>> + Send;
}

impl MakeReal for SharedIndex {
    fn make_event_real(
        &self,
        id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventStoreError>> + Send {
        Self::make_event_real(self, id)
    }
}

impl EventReview for Ports {
    async fn make_real(&self, id: EventId) -> Result<Event, ReviewError> {
        let (store, hub) = (self.lister.clone(), Arc::clone(&self.hub));
        make_real(store, hub, self.engine.clone(), id).await
    }
}

/// See the module documentation.
pub(super) async fn make_real<S: MakeReal + Send + Sync + 'static>(
    store: S,
    hub: Arc<Hub>,
    engine: mpsc::Sender<FromJudge>,
    id: EventId,
) -> Result<Event, ReviewError> {
    let until = after(LIMIT);
    let (begins, begun) = oneshot::channel();
    let (reply, answer) = oneshot::channel();
    tokio::spawn(async move {
        let is_written = tokio::time::timeout_at(until, hub.written(id)).await == Ok(true);
        // Whether anybody still waits makes no difference.
        let _ = begins.send(is_written);
        if !is_written {
            return;
        }
        let stored = in_store(&store, &hub, id).await;
        // The engine may be long in coming, and the index must be free at the stop.
        drop(store);
        let event = stored.clone().ok();
        // Nobody waits any more: the engine must hear of it all the same.
        let _ = reply.send(stored);
        if let Some(event) = event {
            // Fails only when the service stops, and then every feed ends too.
            let _ = engine.send(FromJudge::MadeReal(event)).await;
        }
    });
    // It ends by `until` too, and only it knows whether the statement will run.
    match begun.await {
        Ok(true) => {}
        Ok(false) => return Err(ReviewError::Unavailable),
        Err(_) => return Err(ReviewError::Failed),
    }
    match tokio::time::timeout_at(until, answer).await {
        Ok(Ok(stored)) => stored,
        Ok(Err(_)) => Err(ReviewError::Failed),
        Err(_) => Err(ReviewError::NotKnownYet),
    }
}

async fn in_store<S: MakeReal>(store: &S, hub: &Hub, id: EventId) -> Result<Event, ReviewError> {
    match store.make_event_real(id).await {
        Ok(Some(event)) if Verdict::applies_to(event.kind()) => Ok(event),
        Ok(Some(_)) => Err(ReviewError::WrongKind),
        // The queue was too full for it: its row comes with its close.
        Ok(None) if hub.is_open(id) => Err(ReviewError::Unavailable),
        Ok(None) => Err(ReviewError::UnknownEvent),
        Err(EventStoreError::Unavailable) => Err(ReviewError::Unavailable),
        Err(EventStoreError::Failed | EventStoreError::Permanent) => Err(ReviewError::Failed),
    }
}
