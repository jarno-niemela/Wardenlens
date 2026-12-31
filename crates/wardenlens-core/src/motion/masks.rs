//! The port of the mask page: what is known of the mask of a camera, and the edit of a user
//! (ADR 0017 section 8).

use thiserror::Error;

use super::areas::{AreasEdit, UserAreas};
use super::mask::{LearnedArea, LearningProgress};
use super::picture::Mode;
use crate::camera::CameraId;
use crate::events::VerdictCounts;

/// What the mask does with the events of the camera now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskState {
    /// What is stored is not known yet, so nothing is filtered.
    Loading,
    /// The areas of the user are stored and cannot be read. One may be locked, so nothing is
    /// filtered.
    AreasUnreadable,
    /// The video is not analysed, so nothing is judged.
    NotAnalysed(NotAnalysed),
    /// The user does not want filtering for this camera.
    Off,
    /// Nothing is learned or added yet.
    Learning,
    /// Usual motion inside the mask is filtered.
    Active,
    /// The mask covers over a quarter of the picture, so it filters nothing.
    TooLarge,
}

/// Why the video of a camera is not analysed (ADR 0017 section 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(missing_docs, reason = "the names are those of the ADR")]
pub enum NotAnalysed {
    Disabled,
    NoSubStream,
    CodecUnsupported,
    SourceDown,
    DecoderMissing,
    SandboxUnavailable,
    DecoderFailed,
    WarmingUp,
}

/// The areas of the user, and what a page needs to edit them.
#[derive(Debug, Clone, PartialEq)]
pub struct EditableAreas {
    /// What an edit must name. It changes only with an edit, and when the camera comes to show
    /// another view.
    pub revision: String,
    /// The block of analysed time in which this was read ([`AreasEdit::read_in`]).
    pub read_in_block: u32,
    /// The areas and the switch.
    pub areas: UserAreas,
}

/// The mask of a camera at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskView {
    /// What the mask does.
    pub state: MaskState,
    /// The mode of the camera at its latest frame.
    pub mode: Option<Mode>,
    /// What is learned by day.
    pub learned_by_day: Vec<LearnedArea>,
    /// What is learned in infrared.
    pub learned_in_infrared: Vec<LearnedArea>,
    /// `None` with [`MaskState::Loading`] and [`MaskState::AreasUnreadable`].
    pub user: Option<EditableAreas>,
    /// The closed motion events since the service started.
    pub counts: VerdictCounts,
    /// `None` if it is not known.
    pub progress: Option<LearningProgress>,
}

/// What a user wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskEdit {
    /// [`EditableAreas::revision`] of the page.
    pub revision: String,
    /// The marks and the switch that replace the present ones.
    pub areas: AreasEdit,
    /// Who it is, for the log: a kind and an id, never a name or a secret. Every stored change leaves
    /// a line with it and the camera, written where the result of the store is known: also when
    /// nobody waits for the answer any more, or it was [`MaskError::NotKnownYet`].
    pub by: String,
}

/// Why there is no view, or why an edit was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum MaskError {
    /// No camera has the id.
    #[error("unknown camera")]
    UnknownCamera,
    /// [`MaskState::Loading`]. Only for an edit.
    #[error("the stored mask is not known yet")]
    Loading,
    /// [`MaskState::AreasUnreadable`]. Only for an edit.
    #[error("the stored areas cannot be read")]
    AreasUnreadable,
    /// The camera was removed or changed, or told to learn again, since the service started. The
    /// service has to be started again.
    #[error("the camera shows another view since the service started")]
    OtherView,
    /// The edit names another revision than the present one.
    #[error("the areas were changed since they were read")]
    Outdated,
    /// Nothing has changed; the same can succeed later.
    #[error("the mask cannot be read or changed for now")]
    Unavailable,
    /// The edit has begun and has no result in time: it may still come.
    #[error("it is not known yet whether the mask was changed")]
    NotKnownYet,
}

/// The masks of all cameras.
pub trait MotionMasks {
    /// The mask of `camera`.
    ///
    /// # Errors
    /// [`MaskError::UnknownCamera`], [`MaskError::OtherView`] or [`MaskError::Unavailable`].
    fn view(&self, camera: &CameraId) -> impl Future<Output = Result<MaskView, MaskError>> + Send;

    /// Replaces the areas and the switch of the user. After `Ok` they are stored and hold from the
    /// next frame on. The mask as it is then.
    ///
    /// # Errors
    /// [`MaskError`]. Nothing has changed, except perhaps after [`MaskError::NotKnownYet`]; so what the
    /// answer needs from the store is read before the change is final.
    fn edit(
        &self,
        camera: &CameraId,
        edit: MaskEdit,
    ) -> impl Future<Output = Result<MaskView, MaskError>> + Send;
}
