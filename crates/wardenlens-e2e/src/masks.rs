//! The motion masks the fake world serves (task #912): the real mask of `wardenlens-core` for each camera a test seeds, over
//! which the real `wardenlens-api` routes run. There is no analysis: a test says what is stored, why nothing is analysed and
//! what was counted ([`World::change_mask`](crate::World::change_mask)), and which write has no result in time.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::VerdictCounts;
use wardenlens_core::motion::{
    AreaMark, AreasEdit, CellSet, EditableAreas, LearnedArea, LearningProgress, MaskEdit,
    MaskEffect, MaskError, MaskState, MaskView, Mode, MotionMask, MotionMasks, NotAnalysed,
};
use wardenlens_core::time::Timestamp;

/// How the next write of a camera goes, once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextWrite {
    /// It fails with this error and changes nothing.
    Fails(MaskError),
    /// It has no result in time: `503 not_known_yet`, and what is stored is not known until [`SeededMask::end_write`].
    HasNoResult,
}

/// The filter of one camera. By default it is on, has learned nothing and has counted nothing.
#[derive(Debug, Clone)]
pub struct SeededMask {
    mask: MotionMask,
    /// The view of the camera: another number after it was changed or told to learn again.
    pub view: u32,
    /// What is learned by day, instead of 24 hours of video that teach it to the real mask.
    pub learned_by_day: CellSet,
    /// The same in infrared.
    pub learned_in_infrared: CellSet,
    /// The mode of the camera.
    pub mode: Option<Mode>,
    /// The write without a result.
    open: Option<AreasEdit>,
    /// The areas cannot be read.
    pub is_unreadable: bool,
    /// What is stored is not known yet.
    pub is_loading: bool,
    /// Why nothing is analysed, if nothing is.
    pub not_analysed: Option<NotAnalysed>,
    /// The counts.
    pub counts: VerdictCounts,
    /// How far the learning is.
    pub progress: Option<LearningProgress>,
    /// Consumed by the next write that names the present revision.
    pub next_write: Option<NextWrite>,
}

impl SeededMask {
    fn new() -> Self {
        let mask = MotionMask::new();
        Self {
            progress: Some(mask.progress()),
            mask,
            view: 1,
            learned_by_day: CellSet::default(),
            learned_in_infrared: CellSet::default(),
            mode: Some(Mode::Day),
            open: None,
            is_unreadable: false,
            is_loading: false,
            not_analysed: None,
            counts: VerdictCounts::default(),
            next_write: None,
        }
    }

    /// An edit by somebody else, stored at once.
    pub fn edit(&mut self, edit: &AreasEdit) {
        self.mask.edit_areas(edit);
    }

    /// The write that had no result has one now: `is_stored` or not.
    pub fn end_write(&mut self, is_stored: bool) {
        self.is_loading = false;
        if let Some(edit) = self.open.take().filter(|_| is_stored) {
            self.edit(&edit);
        }
    }

    fn revision(&self) -> String {
        format!("{}-{}", self.view, self.mask.areas().revision())
    }

    /// What the filter does with the seeded learned cells: the rule of ADR 0017 section 5, which the real mask cannot apply to
    /// cells that it has not learned.
    fn effect(&self) -> MaskEffect {
        let mode = self.mode.unwrap_or(Mode::Day);
        let of_mask = MaskEffect::of(self.not_analysed, &self.mask, mode);
        if matches!(of_mask, MaskEffect::NotAnalysed(_) | MaskEffect::Off) {
            return of_mask;
        }
        let areas = self.mask.areas();
        let learned = match mode {
            Mode::Day => self.learned_by_day,
            Mode::Infrared => self.learned_in_infrared,
        };
        let not_watched = areas.cells(AreaMark::NotWatched);
        let ignored = learned
            .difference(not_watched)
            .union(areas.cells(AreaMark::Added))
            .grown()
            .difference(areas.cells(AreaMark::Removed))
            .difference(areas.cells(AreaMark::Locked))
            .difference(not_watched);
        match ignored.len() {
            0 if not_watched.is_empty() => MaskEffect::Learning,
            0..=192 => MaskEffect::Active,
            _ => MaskEffect::TooLarge,
        }
    }

    fn view(&self, since: Timestamp) -> MaskView {
        let state = if self.is_loading {
            MaskState::Loading
        } else if self.is_unreadable {
            MaskState::AreasUnreadable
        } else {
            MaskState::Known(
                self.effect(),
                Box::new(EditableAreas {
                    revision: self.revision(),
                    view: self.view.to_string(),
                    read_in_block: 0,
                    areas: self.mask.areas().clone(),
                }),
            )
        };
        let is_known = !self.is_loading;
        let learned = |cells: CellSet| {
            let area = LearnedArea {
                cells,
                is_new: false,
            };
            Vec::from_iter((is_known && !cells.is_empty()).then_some(area))
        };
        MaskView {
            counts: self.counts,
            counts_since: Some(since),
            progress: self.progress.filter(|_| is_known),
            learned_by_day: learned(self.learned_by_day),
            learned_in_infrared: learned(self.learned_in_infrared),
            ..MaskView::new(state, self.mode, &self.mask)
        }
    }

    fn write(&mut self, edit: MaskEdit) -> Result<(), MaskError> {
        if self.is_loading {
            return Err(MaskError::Loading);
        }
        if self.is_unreadable {
            return Err(MaskError::AreasUnreadable);
        }
        if edit.revision != self.revision() {
            return Err(MaskError::Outdated);
        }
        match self.next_write.take() {
            None => {
                self.edit(&edit.areas);
                Ok(())
            }
            Some(NextWrite::Fails(error)) => Err(error),
            Some(NextWrite::HasNoResult) => {
                (self.is_loading, self.open) = (true, Some(edit.areas));
                Err(MaskError::NotKnownYet)
            }
        }
    }
}

/// The masks of a world. Every clone is the same.
#[derive(Debug, Clone)]
pub(crate) struct FakeMasks {
    masks: Arc<Mutex<BTreeMap<String, SeededMask>>>,
    /// Since when is counted.
    since: Timestamp,
}

impl FakeMasks {
    pub(crate) fn new(since: Timestamp) -> Self {
        Self {
            masks: Arc::default(),
            since,
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, SeededMask>> {
        self.masks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a camera has one: the router of a world without any answers `503`.
    pub(crate) fn is_enabled(&self) -> bool {
        !self.lock().is_empty()
    }

    pub(crate) fn seed(&self, camera: &CameraId) {
        self.lock()
            .insert(camera.as_str().to_owned(), SeededMask::new());
    }

    /// Runs `change` on the mask of `camera`; `false` if it has none.
    pub(crate) fn change(&self, camera: &str, change: impl FnOnce(&mut SeededMask)) -> bool {
        self.lock().get_mut(camera).map(change).is_some()
    }
}

impl MotionMasks for FakeMasks {
    fn view(&self, camera: &CameraId) -> impl Future<Output = Result<MaskView, MaskError>> + Send {
        let masks = self.lock();
        let mask = masks.get(camera.as_str()).ok_or(MaskError::UnknownCamera);
        std::future::ready(mask.map(|mask| mask.view(self.since)))
    }

    fn edit(
        &self,
        camera: &CameraId,
        edit: MaskEdit,
    ) -> impl Future<Output = Result<MaskView, MaskError>> + Send {
        let mut masks = self.lock();
        let mask = masks
            .get_mut(camera.as_str())
            .ok_or(MaskError::UnknownCamera);
        std::future::ready(mask.and_then(|mask| {
            mask.write(edit)?;
            Ok(mask.view(self.since))
        }))
    }
}
