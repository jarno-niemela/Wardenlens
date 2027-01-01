//! The port of the mask page: what is known of the mask of a camera, and the edit of a user
//! (ADR 0017 section 8).

use thiserror::Error;

use super::areas::{AreasEdit, FilterSwitch, UserAreas};
use super::mask::{LearnedArea, LearningProgress, MotionMask};
use super::picture::Mode;
use super::verdict::MaskUse;
use crate::camera::CameraId;
use crate::events::VerdictCounts;
use crate::time::Timestamp;

/// What is known of the areas of the user, and what the mask then does with the events of the camera.
#[derive(Debug, Clone, PartialEq)]
pub enum MaskState {
    /// What is stored is not known yet, so nothing is filtered.
    Loading,
    /// The areas of the user are stored and cannot be read. One may be locked, so nothing is
    /// filtered.
    AreasUnreadable,
    /// They are known.
    Known(MaskEffect, Box<EditableAreas>),
}

/// What the mask does with the events of the camera now. Several of these can hold at a time; **the
/// first in this order is told**, so [`Active`](Self::Active) means that nothing else holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskEffect {
    /// The video is not analysed, so nothing is judged, whatever the switch and the mask are.
    NotAnalysed(NotAnalysed),
    /// The user does not want filtering for this camera, however large the mask is.
    Off,
    /// The mask covers over a quarter of the picture, so it filters nothing.
    TooLarge,
    /// The mask is empty: nothing is learned or added, or all of it is removed or locked.
    Learning,
    /// Usual motion inside the mask is filtered.
    Active,
}

impl MaskEffect {
    /// What `mask` does in this mode. `not_analysed` says why the video is not analysed, if it is not.
    #[must_use]
    pub fn of(not_analysed: Option<NotAnalysed>, mask: &MotionMask, mode: Mode) -> Self {
        match (not_analysed, mask.areas().filter(), MaskUse::of(mask, mode)) {
            (Some(cause), ..) => Self::NotAnalysed(cause),
            (None, FilterSwitch::Off, _) => Self::Off,
            (None, FilterSwitch::On, MaskUse::TooLarge) => Self::TooLarge,
            (None, FilterSwitch::On, MaskUse::Learning) => Self::Learning,
            (None, FilterSwitch::On, MaskUse::Active) => Self::Active,
        }
    }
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
    /// Names the view of the camera for which the areas are. Areas drawn for another view do not fit: a page must not
    /// offer to keep them.
    pub view: String,
    /// The block of analysed time in which this was read ([`AreasEdit::read_in`]).
    pub read_in_block: u32,
    /// The areas and the switch.
    pub areas: UserAreas,
}

/// The mask of a camera at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskView {
    /// The areas of the user and what the mask does.
    pub state: MaskState,
    /// The mode of the camera at its latest frame.
    pub mode: Option<Mode>,
    /// What is learned by day. Empty while it is not known.
    pub learned_by_day: Vec<LearnedArea>,
    /// What is learned in infrared. Empty while it is not known.
    pub learned_in_infrared: Vec<LearnedArea>,
    /// The closed motion events since `counts_since`.
    pub counts: VerdictCounts,
    /// When the counting began: with the service. `None` if it is not known.
    pub counts_since: Option<Timestamp>,
    /// `None` if it is not known.
    pub progress: Option<LearningProgress>,
}

impl MaskView {
    /// What `mask` has learned, beside `state`. Learned areas are new only if the areas of the user are
    /// known and the filter is on: nothing is announced while it does nothing (ADR 0017 section 12).
    /// Counts and progress are still to be filled in.
    #[must_use]
    pub fn new(state: MaskState, mode: Option<Mode>, mask: &MotionMask) -> Self {
        let (is_known, tells_new) = match &state {
            MaskState::Loading => (false, false),
            MaskState::AreasUnreadable => (true, false),
            MaskState::Known(_, user) => (true, user.areas.filter() == FilterSwitch::On),
        };
        let learned = |mode| {
            let mut areas = mask.learned_areas(mode);
            areas.retain(|_| is_known);
            for area in &mut areas {
                area.is_new &= tells_new;
            }
            areas
        };
        Self {
            learned_by_day: learned(Mode::Day),
            learned_in_infrared: learned(Mode::Infrared),
            state,
            mode,
            counts: VerdictCounts::default(),
            counts_since: None,
            progress: None,
        }
    }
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
    /// If the service stops before the result is known, a warning that says as much is all there is.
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
    /// The camera was added, removed or changed, or told to learn again, since the service started.
    /// The service has to be started again.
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
    /// **An edit that has begun goes on when the caller leaves** (the future is dropped), as it does after
    /// [`MaskError::NotKnownYet`]: it is stored, used and logged as if somebody still waited. One that has
    /// not begun by then is dropped, and nothing changes.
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
