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
use crate::wiring::index::EventStoreError;

/// The longest a user waits for an answer (ADR 0017 section 8).
pub(super) const LIMIT: Duration = Duration::from_secs(5);

impl EventReview for Ports {
    async fn make_real(&self, id: EventId) -> Result<Event, ReviewError> {
        let index = self.lister.clone();
        let statement = move || async move { index.make_event_real(id).await };
        make_real(statement, Arc::clone(&self.hub), self.engine.clone(), id).await
    }
}

/// See the module documentation. `statement` makes the event `id` real in the store, if it is of a kind that is judged, and gives it
/// as it is stored then; `None` if there is none with this id.
pub(super) async fn make_real<F, S>(
    statement: S,
    hub: Arc<Hub>,
    engine: mpsc::Sender<FromJudge>,
    id: EventId,
) -> Result<Event, ReviewError>
where
    S: FnOnce() -> F + Send + 'static,
    F: Future<Output = Result<Option<Event>, EventStoreError>> + Send,
{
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
        // The statement has let go of the index then: the engine may be long in coming, and the index must be free at the stop.
        let stored = outcome(statement().await, &hub, id);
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

/// What the result of the statement means.
fn outcome(
    result: Result<Option<Event>, EventStoreError>,
    hub: &Hub,
    id: EventId,
) -> Result<Event, ReviewError> {
    match result {
        Ok(Some(event)) if Verdict::applies_to(event.kind()) => Ok(event),
        Ok(Some(_)) => Err(ReviewError::WrongKind),
        // The queue was too full for it: its row comes with its close.
        Ok(None) if hub.is_open(id) => Err(ReviewError::Unavailable),
        Ok(None) => Err(ReviewError::UnknownEvent),
        Err(EventStoreError::Unavailable) => Err(ReviewError::Unavailable),
        Err(EventStoreError::Failed | EventStoreError::Permanent) => Err(ReviewError::Failed),
    }
}
