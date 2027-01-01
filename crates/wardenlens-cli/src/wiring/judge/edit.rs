//! The change of a mask by a user, from the request to its line in the log (ADR 0017 section 8, #920).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{
    AreaMark, AreasEdit, FilterSwitch, MaskEdit, MaskError, MaskView, UserAreas,
};

use super::port::LIMIT;
use super::store::{Place, StoreError};

/// What a caller gets.
pub(super) type Look = Result<MaskView, MaskError>;

/// Whoever claims an edit first decides about it: the camera, which begins it, or the caller, which leaves.
#[derive(Clone, Default)]
struct Claim(Arc<AtomicBool>);

impl Claim {
    fn is_first(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }
}

/// An edit that waits to begin.
pub(super) struct Asked {
    pub(super) edit: MaskEdit,
    /// The caller waits until then.
    until: Instant,
    claim: Claim,
    answer: oneshot::Sender<Look>,
}

/// Whoever waits for the end of an edit. When it is dropped, the edit does not begin any more.
pub(super) struct Waiter {
    claim: Claim,
    answer: oneshot::Receiver<Look>,
}

impl Asked {
    pub(super) fn new(edit: MaskEdit) -> (Self, Waiter) {
        let ((sender, answer), claim) = (oneshot::channel(), Claim::default());
        let asked = Self {
            edit,
            until: Instant::now()
                .checked_add(LIMIT)
                .unwrap_or_else(Instant::now),
            claim: claim.clone(),
            answer: sender,
        };
        (asked, Waiter { claim, answer })
    }

    pub(super) fn refuse(self, error: MaskError) {
        let _ = self.answer.send(Err(error)); // it may have left
    }

    /// Stores `areas`, which are those of the camera after this edit; `None` if the caller has left.
    pub(super) fn begin(
        self,
        camera: &CameraId,
        areas: UserAreas,
        place: Place,
    ) -> Option<Editing> {
        let is_first = self.claim.is_first();
        is_first.then(|| {
            let change = Change {
                camera: camera.clone(),
                by: self.edit.by,
                areas,
            };
            Editing {
                task: tokio::spawn(store(place, change.clone())),
                edit: self.edit.areas,
                until: self.until,
                change,
                answer: self.answer,
            }
        })
    }
}

impl Waiter {
    /// The answer, or what is known without one: the edit has begun, or it never will.
    pub(super) async fn answer(mut self, limit: std::time::Duration) -> Look {
        match tokio::time::timeout(limit, &mut self.answer).await {
            Ok(Ok(answer)) => answer,
            _ if self.claim.is_first() => Err(MaskError::Unavailable),
            _ => Err(MaskError::NotKnownYet),
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let _ = self.claim.is_first();
    }
}

/// An edit that has begun. Its task goes on when this is dropped.
pub(super) struct Editing {
    task: JoinHandle<Result<(), StoreError>>,
    pub(super) edit: AreasEdit,
    /// Without an answer until then, nobody is told any more what became of it.
    pub(super) until: Instant,
    pub(super) change: Change,
    pub(super) answer: oneshot::Sender<Look>,
}

impl Editing {
    /// Waits for the end of the one there is; never ends if there is none. Cancel-safe.
    pub(super) async fn end(editing: &mut Option<Self>) -> Result<(), StoreError> {
        match editing {
            Some(editing) => match (&mut editing.task).await {
                Ok(result) => result,
                Err(error) => {
                    tracing::error!(camera = %editing.change.camera, is_panic = error.is_panic(), "storing a change of the motion mask has failed");
                    editing.change.has_no_answer(&StoreError::Unfinished);
                    Err(StoreError::Unfinished)
                }
            },
            None => std::future::pending().await,
        }
    }
}

/// Stores the areas and says so in the log, whoever still waits.
async fn store(place: Place, change: Change) -> Result<(), StoreError> {
    let result = place.save_edit(&change.areas).await;
    match &result {
        Ok(()) => change.log(),
        Err(error) => change.has_no_answer(error),
    }
    result
}

/// An edit that has ended, with the caller that may still wait.
pub(super) struct Ended {
    answer: oneshot::Sender<Look>,
    result: Result<(), MaskError>,
}

impl Ended {
    pub(super) const fn new(answer: oneshot::Sender<Look>, result: Result<(), MaskError>) -> Self {
        Self { answer, result }
    }

    pub(super) fn tell(self, look: impl FnOnce() -> Look) {
        let _ = self.answer.send(self.result.and_then(|()| look())); // it may have left
    }
}

/// Who changed what.
#[derive(Debug, Clone)]
pub(super) struct Change {
    pub(super) camera: CameraId,
    by: String,
    /// All areas after it.
    pub(super) areas: UserAreas,
}

impl Change {
    /// A large area can blind a camera, so everybody who draws one is named.
    pub(super) fn log(&self) {
        let [added, removed, locked, not_watched] = self.cells();
        tracing::info!(
            camera = %self.camera,
            by = self.by,
            added,
            removed,
            locked,
            not_watched,
            filter = self.is_filter_on(),
            "the motion mask was changed"
        );
    }

    /// It may be stored all the same, and the service may stop before it knows. So this line says all that the other would.
    pub(super) fn has_no_answer(&self, error: &StoreError) {
        let [added, removed, locked, not_watched] = self.cells();
        tracing::warn!(
            camera = %self.camera,
            by = self.by,
            added,
            removed,
            locked,
            not_watched,
            filter = self.is_filter_on(),
            error = %error,
            "no answer of the store says that a change of the motion mask is stored"
        );
    }

    /// One of the two lines above follows, also when the service stops before the store has answered.
    pub(super) fn is_late(&self) {
        tracing::warn!(
            camera = %self.camera,
            by = self.by,
            "the store has not answered a change of the motion mask for 5 s; nothing is filtered for this camera until it does"
        );
    }

    /// How many are added, removed, locked and not watched.
    fn cells(&self) -> [u32; 4] {
        [
            AreaMark::Added,
            AreaMark::Removed,
            AreaMark::Locked,
            AreaMark::NotWatched,
        ]
        .map(|mark| self.areas.cells(mark).len())
    }

    fn is_filter_on(&self) -> bool {
        self.areas.filter() == FilterSwitch::On
    }
}
