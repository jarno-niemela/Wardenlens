//! The change of a mask by a user, from the request to its line in the log (ADR 0017 section 8, #920).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{
    AreaMark, AreasEdit, FilterSwitch, MaskEdit, MaskError, MaskView, UserAreas,
};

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
                    tracing::error!(camera = %editing.change.camera, by = editing.change.by, is_panic = error.is_panic(), "storing a change of the motion mask has failed");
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
        Err(error) => tracing::warn!(
            camera = %change.camera,
            by = change.by,
            error = %error,
            "no answer of the store says that a change of the motion mask is stored"
        ),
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
        let cells = |mark| self.areas.cells(mark).len();
        tracing::info!(
            camera = %self.camera,
            by = self.by,
            added = cells(AreaMark::Added),
            removed = cells(AreaMark::Removed),
            locked = cells(AreaMark::Locked),
            filter = self.areas.filter() == FilterSwitch::On,
            "the motion mask was changed"
        );
    }
}
