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
//! the store and the engine, and the task writes who changed what into the log.
//!
//! A failed commit leaves open whether the event is stored as real. The answer is `NotKnownYet` then too, and the engine hears of it:
//! showing an event that the store may still hide does no harm, hiding one that it shows would.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc, oneshot};
use wardenlens_core::events::{Event, EventId, EventReview, ReviewError, Verdict};
use wardenlens_core::user::PrincipalKey;

use super::judges::FromJudge;
use super::{Hub, Ports, after};
use crate::wiring::index::{EventStoreError, MadeReal};

/// The longest a user waits for an answer (ADR 0017 section 8).
pub(super) const LIMIT: Duration = Duration::from_secs(5);
/// The corrections under way at once. As long as the start-up recovery fails nobody reads the engine's queue; once that is full the
/// tasks of the stored corrections wait, and these are all there can be.
pub(super) const MAX_AT_ONCE: usize = 16;

/// What a correction needs besides the store.
#[derive(Clone)]
pub(super) struct Review {
    hub: Arc<Hub>,
    engine: mpsc::Sender<FromJudge>,
    slots: Arc<Semaphore>,
}

impl EventReview for Ports {
    async fn make_real(&self, id: EventId, by: PrincipalKey) -> Result<Event, ReviewError> {
        let index = self.lister.clone();
        let statement = move || async move { index.make_event_real(id).await };
        self.review.make_real(statement, id, by).await
    }
}

impl Review {
    pub(super) fn new(hub: Arc<Hub>, engine: mpsc::Sender<FromJudge>) -> Self {
        let slots = Arc::new(Semaphore::new(MAX_AT_ONCE));
        Self { hub, engine, slots }
    }

    /// See the module documentation. `statement` makes the event `id` real in the store, if it is of a kind that is judged; `None` if
    /// there is none with this id. `by` asks for it.
    pub(super) async fn make_real<F, S>(
        &self,
        statement: S,
        id: EventId,
        by: PrincipalKey,
    ) -> Result<Event, ReviewError>
    where
        S: FnOnce() -> F + Send + 'static,
        F: Future<Output = Result<Option<MadeReal>, EventStoreError>> + Send,
    {
        let until = after(LIMIT);
        let slot = Arc::clone(&self.slots).try_acquire_owned();
        let slot = slot.map_err(|_| ReviewError::Unavailable)?;
        let (hub, engine) = (Arc::clone(&self.hub), self.engine.clone());
        let (begins, begun) = oneshot::channel();
        let (reply, answer) = oneshot::channel();
        tokio::spawn(async move {
            // Until the engine has the message.
            let _slot = slot;
            let is_written = tokio::time::timeout_at(until, hub.written(id)).await == Ok(true);
            // Whether anybody still waits makes no difference.
            let _ = begins.send(is_written);
            if !is_written {
                return;
            }
            // The statement has let go of the index then: the engine may be long in coming, and the index must be free at the stop.
            let (outcome, message) = outcome(statement().await, &hub, id, by);
            // Nobody waits any more: the engine must hear of it all the same.
            let _ = reply.send(outcome);
            if let Some(message) = message {
                // Fails only when the service stops, and then every feed ends too.
                let _ = engine.send(message).await;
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
}

/// What the result of the statement means: the user's answer, and what the engine hears. Every word of a user that the store took,
/// or may have taken, is one line in the log.
fn outcome(
    result: Result<Option<MadeReal>, EventStoreError>,
    hub: &Hub,
    id: EventId,
    by: PrincipalKey,
) -> (Result<Event, ReviewError>, Option<FromJudge>) {
    let failed = |cause| (Err(cause), None);
    let is_known = !matches!(result, Ok(Some(MadeReal::NotKnown(_))));
    let (event, stored, is_change) = match result {
        Ok(Some(MadeReal::Unchanged(e))) if !Verdict::applies_to(e.kind()) => {
            return failed(ReviewError::WrongKind);
        }
        Ok(Some(MadeReal::Changed(e))) => (e, "changed", true),
        Ok(Some(MadeReal::Unchanged(e))) => (e, "real before", false),
        Ok(Some(MadeReal::NotKnown(e))) => (e, "not known", true),
        // The queue was too full for it: its row comes with its close.
        Ok(None) if hub.is_open(id) => return failed(ReviewError::Unavailable),
        Ok(None) => return failed(ReviewError::UnknownEvent),
        Err(EventStoreError::Unavailable) => return failed(ReviewError::Unavailable),
        Err(EventStoreError::Failed | EventStoreError::Permanent) => {
            return failed(ReviewError::Failed);
        }
    };
    let (kind, who) = match by {
        PrincipalKey::User(user) => ("user", user.get().to_string()),
        PrincipalKey::Token(token) => ("token", token.as_str().to_owned()),
    };
    tracing::info!(event = id.get(), camera = %event.camera(), by = kind, id = who, stored, "an admin said that an event is no false alarm");
    let answer = if is_known {
        Ok(event.clone())
    } else {
        Err(ReviewError::NotKnownYet)
    };
    (answer, Some(FromJudge::MadeReal { event, is_change }))
}
