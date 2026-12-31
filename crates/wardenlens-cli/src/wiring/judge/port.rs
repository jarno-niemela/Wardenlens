//! What the pages of the mask ask, and who answers (ADR 0017 section 8, #920).
//!
//! ```text
//! request --> Masks port --(views 16, edits 4 per camera)--> judge task, or a keeper for a camera without one
//!    ^            |                                              |
//!    +------------+<------------ answer, or 5 s are over --------+
//! ```
//!
//! **Neither waits for the other.** A request finds no room and is refused, or waits for 5 s at most. The task of the camera
//! looks at a request between two frames and never waits for the store.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::VerdictCounts;
use wardenlens_core::motion::{
    MaskEdit, MaskError, MaskState, MaskView, Mode, MotionMasks, NotAnalysed,
};
use wardenlens_core::time::{Clock as _, Timestamp};
use wardenlens_index::Registration;
use wardenlens_ingest::CancelToken;

use super::super::SystemClock;
use super::super::analysis::State;
use super::edit::{Asked, Look};
use super::kept::Kept;
use super::store::Masks;

/// The requests that wait for the task of one camera.
const VIEWS: usize = 16;
const EDITS: usize = 4;
/// A caller waits so long. The store gives up after 2.5 s.
pub(super) const LIMIT: Duration = Duration::from_secs(5);

/// Where the requests for one camera go.
pub(super) struct Desk {
    views: mpsc::Sender<oneshot::Sender<Look>>,
    edits: mpsc::Sender<Asked>,
    home: Option<(Masks, Registration)>,
}

/// Where its task finds them.
pub(super) struct Requests {
    pub(super) views: mpsc::Receiver<oneshot::Sender<Look>>,
    pub(super) edits: mpsc::Receiver<Asked>,
}

impl Desk {
    pub(super) fn new(home: Option<(Masks, Registration)>) -> (Self, Requests) {
        let ((views, asked), (edits, wanted)) = (mpsc::channel(VIEWS), mpsc::channel(EDITS));
        let requests = Requests {
            views: asked,
            edits: wanted,
        };
        (Self { views, edits, home }, requests)
    }

    async fn view(&self) -> Look {
        let (answer, view) = oneshot::channel();
        self.views
            .try_send(answer)
            .map_err(|_| MaskError::Unavailable)?;
        let view = tokio::time::timeout(LIMIT, view).await;
        view.map_or(Err(MaskError::Unavailable), |view| {
            view.unwrap_or(Err(MaskError::Unavailable))
        })
    }

    async fn edit(&self, edit: MaskEdit) -> Look {
        let (asked, caller) = Asked::new(edit);
        self.edits
            .try_send(asked)
            .map_err(|_| MaskError::Unavailable)?;
        caller.answer(LIMIT).await
    }
}

/// Holds the mask of a camera that has no judge, because it is not analysed.
pub(super) async fn keep(
    mut kept: Kept,
    state: watch::Receiver<State>,
    mut asked: Requests,
    stop: CancelToken,
) -> Kept {
    loop {
        let look = |kept: &Kept| kept.view(None, not_analysed(*state.borrow()));
        tokio::select! {
            biased;
            () = stop.cancelled() => return kept,
            done = kept.job() => {
                if let Some(ended) = kept.take(done) {
                    ended.tell(|| look(&kept));
                }
            }
            Some(edit) = asked.edits.recv(), if kept.is_free() => kept.begin(edit),
            Some(view) = asked.views.recv() => {
                let _ = view.send(look(&kept)); // it may have left
            }
        }
    }
}

/// What the judge of a camera says.
pub(super) fn judged(kept: &Kept, mode: Option<Mode>, state: State) -> Look {
    let mut view = kept.view(mode, not_analysed(state))?;
    if view.state != MaskState::Loading {
        view.progress = Some(kept.mask().progress());
    }
    Ok(view)
}

const fn not_analysed(state: State) -> Option<NotAnalysed> {
    Some(match state {
        State::Analysing => return None,
        State::WarmingUp => NotAnalysed::WarmingUp,
        State::Disabled => NotAnalysed::Disabled,
        State::NoSubStream => NotAnalysed::NoSubStream,
        State::CodecUnsupported => NotAnalysed::CodecUnsupported,
        State::SourceDown => NotAnalysed::SourceDown,
        State::DecoderMissing => NotAnalysed::DecoderMissing,
        State::SandboxUnavailable => NotAnalysed::SandboxUnavailable,
        State::DecoderFailed => NotAnalysed::DecoderFailed,
    })
}

type Counts = dyn Fn(&CameraId) -> VerdictCounts + Send + Sync;

/// The masks of all cameras, for the routes.
#[derive(Clone)]
pub(in super::super) struct MaskPort {
    desks: Arc<BTreeMap<CameraId, Desk>>,
    masks: Masks,
    counts: Arc<Counts>,
    since: Timestamp,
}

impl MaskPort {
    /// Made when the service starts: `counts` counts from now on.
    pub(super) fn new(
        desks: Arc<BTreeMap<CameraId, Desk>>,
        masks: Masks,
        counts: impl Fn(&CameraId) -> VerdictCounts + Send + Sync + 'static,
    ) -> Self {
        let counts = Arc::new(counts);
        Self {
            desks,
            masks,
            counts,
            since: SystemClock.now(),
        }
    }

    async fn desk(&self, camera: &CameraId) -> Result<&Desk, MaskError> {
        if let Some(desk) = self.desks.get(camera) {
            return Ok(desk);
        }
        // One that is there but has no task was added since the start, or did not start.
        Err(match self.masks.has_camera(camera).await {
            Ok(true) => MaskError::OtherView,
            Ok(false) => MaskError::UnknownCamera,
            Err(_) => MaskError::Unavailable,
        })
    }

    fn with_counts(&self, camera: &CameraId, look: Look) -> Look {
        look.map(|view| MaskView {
            counts: (self.counts)(camera),
            counts_since: Some(self.since),
            ..view
        })
    }
}

impl MotionMasks for MaskPort {
    async fn view(&self, camera: &CameraId) -> Look {
        let desk = self.desk(camera).await?;
        // The task of the camera hears of another view only when it saves. If the store is too busy to say so, a page
        // still gets what the service does now.
        if let Some((masks, of)) = &desk.home
            && let Ok(false) = masks.is_registered(of).await
        {
            return Err(MaskError::OtherView);
        }
        self.with_counts(camera, desk.view().await)
    }

    async fn edit(&self, camera: &CameraId, edit: MaskEdit) -> Look {
        let desk = self.desk(camera).await?;
        self.with_counts(camera, desk.edit(edit).await)
    }
}
