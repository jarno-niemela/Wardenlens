//! The mask of one camera and its way to the store and back (ADR 0017 section 4, #827).
//!
//! ```text
//! start: store --> Loading --> Used, or Unused when an area may be locked
//! slot ends --> due --> one job at a time --> store          stop: wait for the job, save what is still due
//! edit of a user --> store --> used from the next frame on
//!                    |-- no answer for 5 s --> Overdue until there is one
//!                    `-- nobody knows what became of the write --> Loading
//! ```
//!
//! The judge owns this and is never held up: it only starts a job and looks later what became of it.
//! **In doubt nothing is filtered**: not before the stored state is known, and not when there are areas that cannot be read.
//! Nothing is saved before the stored state is known either, or an empty mask would replace what was learned in weeks.
//! [`Permission`] is the only place that decides this, and [`Kept::usable`] the only mask that a judge may ask.
//!
//! **An edit is stored first** and used only then. The task that stores it belongs to nobody, so it ends and writes its line
//! in the log whoever has left meanwhile. Between two edits, and beside them, the areas are stored with what is learned,
//! because a cell became new or a removal is over ([`Place`]).
//!
//! A mask has no clock in it. Its slots and hours count analysed video, so the time while the service is off does not count and
//! a step of the clock changes nothing.

use std::sync::LazyLock;
use std::time::Duration;

use tokio::task::{JoinError, JoinSet};
use tokio::time::{Instant, sleep_until};
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{
    EditableAreas, FilterSwitch, MaskEdit, MaskEffect, MaskError, MaskState, MaskUse, MaskView,
    Mode, MotionMask, NotAnalysed, Report, SlotEnd, UserAreas,
};
use wardenlens_index::{IndexError, Registration};

use super::edit::{Asked, Change, Editing, Ended};
use super::store::{Known, Masks, Place, StoreError};

/// The wait before a mask that could not be read is read again. It doubles up to [`LONGEST_RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_mins(5);
/// The least time between two warnings of a camera that its mask was not saved.
const REPEAT: Duration = Duration::from_hours(1);
/// No save starts later than this before the end of the stop. One takes 2.5 s at most, and then the index has to close.
pub(super) const LAST_START: Duration = Duration::from_secs(3);

/// Why a stop saves nothing.
const NOT_KNOWN: &str = "it is not known which areas are stored";

/// The mask that is used while the real one may not be.
static NOTHING: LazyLock<MotionMask> = LazyLock::new(MotionMask::new);

/// Whether the judge may use the mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    /// What is stored is not known yet, or not any more.
    Loading,
    /// The same, because the store does not answer an edit. Nothing has to be read if it does.
    Overdue,
    Used,
    /// Not before the next start.
    Unused(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// The areas of the user cannot be read.
    AreasUnreadable,
    /// The camera shows another view.
    OtherView,
    /// The read itself broke off.
    NotRead,
}

/// When the mask has to be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Due {
    /// It is saved, or on its way.
    No,
    /// Only the time went on: at the stop.
    AtStop,
    /// At the end of a slot, or at the stop.
    AtSlotEnd,
}

/// What a job brings back.
pub(super) enum Done {
    /// `None`: the camera shows another view.
    Loaded(Option<Box<Known>>),
    Saved {
        result: Result<(), StoreError>,
        /// The areas were to be saved too.
        has_areas: bool,
    },
    Edited(Result<(), StoreError>),
    /// The edit on its way has no answer yet, and its caller waits no longer.
    Late,
}

/// See the module documentation.
pub(super) struct Kept {
    camera: CameraId,
    mask: MotionMask,
    permission: Permission,
    /// Where it is saved; `None` when it is not, or no longer.
    home: Option<Place>,
    /// Where an edit is stored, also when what is learned is no longer saved.
    place: Option<Place>,
    /// The job on its way: one or none, and one more that reads again.
    job: JoinSet<Done>,
    due: Due,
    /// The areas are not what is stored.
    are_areas_due: bool,
    /// The next save does not wait for the end of a slot.
    is_urgent: bool,
    /// What was learned was read, or never will be.
    knows_learned: bool,
    /// The edit on its way: one or none.
    editing: Option<Editing>,
    /// An edit of which nobody knows whether it is stored.
    unsure: Option<Change>,
    /// The last warning that it was not saved.
    warned: Option<Instant>,
}

impl Kept {
    /// Begins to read what is stored in `home`. Without one, `mask` is used at once and never saved.
    pub(super) fn new(
        camera: CameraId,
        mask: MotionMask,
        home: Option<(Masks, Registration)>,
    ) -> Self {
        let mut job = JoinSet::new();
        let home = home.map(Place::new);
        let permission = if let Some(place) = home.clone() {
            job.spawn(load(camera.clone(), place));
            Permission::Loading
        } else {
            Permission::Used
        };
        Self {
            camera,
            mask,
            permission,
            place: home.clone(),
            home,
            job,
            due: Due::No,
            are_areas_due: false,
            is_urgent: false,
            knows_learned: false,
            editing: None,
            unsure: None,
            warned: None,
        }
    }

    /// The mask for the judge: an empty one as long as the real one may not filter.
    pub(super) fn usable(&self) -> &MotionMask {
        match self.permission {
            Permission::Used => &self.mask,
            Permission::Loading | Permission::Overdue | Permission::Unused(_) => &NOTHING,
        }
    }

    /// Whether [`usable`](Self::usable) is the real mask. When this ends, what was seen with that mask is in doubt.
    pub(super) fn is_used(&self) -> bool {
        self.permission == Permission::Used
    }

    /// What is learned, whether it is used or not.
    pub(super) const fn mask(&self) -> &MotionMask {
        &self.mask
    }

    /// How the mask of this mode is used, for the log. Only an `active` one filters.
    pub(super) fn text(&self, mode: Mode) -> &'static str {
        let filter = self.mask.areas().filter();
        match (self.permission, MaskUse::of(&self.mask, mode)) {
            (Permission::Loading | Permission::Overdue, _) => "loading",
            (Permission::Unused(_), _) => "not_used",
            (Permission::Used, _) if filter == FilterSwitch::Off => "off",
            (Permission::Used, MaskUse::Active) => "active",
            (Permission::Used, MaskUse::TooLarge) => "too_large",
            (Permission::Used, _) => "learning",
        }
    }

    /// Learns from the report and saves the mask at the end of a slot if that is due.
    pub(super) fn observe(&mut self, report: &Report<'_>) -> Option<SlotEnd> {
        let end = self.mask.observe(report)?;
        // They change only in a slot that has something to save.
        self.are_areas_due |= end.should_save_areas;
        let due = if end.should_save {
            Due::AtSlotEnd
        } else {
            Due::AtStop
        };
        self.due = self.due.max(due);
        self.save();
        Some(end)
    }

    /// Saves what is due at the end of a slot, unless a job is on its way.
    fn save(&mut self) {
        if self.due == Due::AtSlotEnd
            && self.job.is_empty()
            && self.permission != Permission::Overdue // it would leave its marks out
            && let Some(place) = self.home.clone()
        {
            (self.due, self.is_urgent) = (Due::No, false);
            let (areas, learned) = (self.take_areas(), self.mask.to_bytes());
            let has_areas = areas.is_some();
            self.job.spawn(async move {
                let result = place.save(areas, learned).await;
                Done::Saved { result, has_areas }
            });
        }
    }

    /// The areas if they are to be stored. Those that nobody can read stay as they are.
    fn take_areas(&mut self) -> Option<UserAreas> {
        let is_due = self.permission == Permission::Used && self.are_areas_due;
        self.are_areas_due &= !is_due;
        is_due.then(|| self.mask.areas().clone())
    }

    /// The end of a job or an edit on its way, or that this takes too long; never when there is none. Cancel-safe.
    pub(super) async fn job(&mut self) -> Result<Done, JoinError> {
        let until = self.editing.as_ref().map(|editing| editing.until);
        let until = until.filter(|_| self.is_used());
        tokio::select! {
            biased;
            result = Editing::end(&mut self.editing) => Ok(Done::Edited(result)),
            () = sleep_until(until.unwrap_or_else(Instant::now)), if until.is_some() => Ok(Done::Late),
            Some(done) = self.job.join_next() => done,
        }
    }

    /// Returns the edit that has ended with this, if one has.
    pub(super) fn take(&mut self, done: Result<Done, JoinError>) -> Option<Ended> {
        let ended = self.settle(done);
        if self.is_used()
            && let Some(place) = self.place.clone().filter(Place::is_unsure)
        {
            self.permission = Permission::Loading;
            self.job.spawn(load(self.camera.clone(), place));
        }
        ended
    }

    fn settle(&mut self, done: Result<Done, JoinError>) -> Option<Ended> {
        match done {
            Ok(Done::Edited(result)) => return self.edited(result),
            Ok(Done::Late) => {
                self.permission = Permission::Overdue;
                if let Some(editing) = &self.editing {
                    editing.change.is_late();
                }
            }
            Ok(Done::Loaded(Some(stored))) => self.loaded(*stored),
            Ok(Done::Saved { result: Ok(()), .. }) => {
                if self.is_urgent {
                    self.save();
                }
            }
            Ok(Done::Saved {
                result: Err(error),
                has_areas,
            }) => {
                self.due = Due::AtSlotEnd;
                self.are_areas_due |= has_areas;
                match error {
                    StoreError::Stopping => {}
                    StoreError::OtherView => {
                        self.home = None;
                        tracing::warn!(camera = %self.camera, error = %error, "what is learned of this camera is no longer saved");
                    }
                    error => self.not_saved(&error),
                }
            }
            Ok(Done::Loaded(None)) => {
                self.home = None;
                self.permission = Permission::Unused(Why::OtherView);
                tracing::warn!(
                    camera = %self.camera,
                    "the camera was removed or shows another view since the service started; nothing is filtered or saved for it until the next start"
                );
            }
            Err(error) if self.permission == Permission::Loading => {
                self.home = None;
                self.permission = Permission::Unused(Why::NotRead);
                tracing::error!(
                    camera = %self.camera,
                    is_panic = error.is_panic(),
                    "reading what is known of this camera has failed; nothing is filtered or saved for it until the next start"
                );
            }
            Err(error) => {
                self.home = None;
                tracing::error!(
                    camera = %self.camera,
                    is_panic = error.is_panic(),
                    "keeping what is learned of this camera has failed; it is not saved until the next start"
                );
            }
        }
        None
    }

    /// What a page is told of the mask, for a camera in this `mode` that is analysed or not. Without the counts and the
    /// progress.
    pub(super) fn view(
        &self,
        mode: Option<Mode>,
        not_analysed: Option<NotAnalysed>,
    ) -> Result<MaskView, MaskError> {
        let state = match self.permission {
            Permission::Loading | Permission::Overdue | Permission::Unused(Why::NotRead) => {
                MaskState::Loading
            }
            Permission::Unused(Why::AreasUnreadable) => MaskState::AreasUnreadable,
            Permission::Unused(Why::OtherView) => return Err(MaskError::OtherView),
            Permission::Used => {
                let areas = self.mask.areas().clone();
                let place = self.place.as_ref();
                let revision = place.map(|place| place.revision(&areas));
                let user = EditableAreas {
                    revision: revision.unwrap_or_default(),
                    view: place.map_or_default(Place::view),
                    read_in_block: self.mask.progress().blocks,
                    areas,
                };
                let mode = mode.unwrap_or(Mode::Day); // before the first frame
                MaskState::Known(
                    MaskEffect::of(not_analysed, &self.mask, mode),
                    Box::new(user),
                )
            }
        };
        Ok(MaskView::new(state, mode, &self.mask))
    }

    /// Whether the next edit may [`begin`](Self::begin).
    pub(super) const fn is_free(&self) -> bool {
        self.editing.is_none()
    }

    /// Begins to store an edit, or refuses it. One whose caller has left is dropped.
    pub(super) fn begin(&mut self, asked: Asked) {
        match self.check(&asked.edit) {
            Err(error) => asked.refuse(error),
            Ok(place) => {
                let areas = self.mask.edited_areas(&asked.edit.areas);
                self.editing = asked.begin(&self.camera, areas, place);
            }
        }
    }

    fn check(&self, edit: &MaskEdit) -> Result<Place, MaskError> {
        match self.permission {
            Permission::Loading | Permission::Overdue | Permission::Unused(Why::NotRead) => {
                Err(MaskError::Loading)
            }
            Permission::Unused(Why::AreasUnreadable) => Err(MaskError::AreasUnreadable),
            Permission::Unused(Why::OtherView) => Err(MaskError::OtherView),
            Permission::Used => {
                let place = self.place.clone().ok_or(MaskError::Unavailable)?;
                if place.revision(self.mask.areas()) == edit.revision {
                    Ok(place)
                } else {
                    Err(MaskError::Outdated)
                }
            }
        }
    }

    /// The store has answered: uses the edit if it is stored.
    fn edited(&mut self, result: Result<(), StoreError>) -> Option<Ended> {
        let editing = self.editing.take()?;
        if self.permission == Permission::Overdue {
            self.permission = Permission::Used; // unless it has to be read again, which `take` looks for
        }
        let result = result.map_err(|error| refusal(&error));
        match result {
            Ok(()) => {
                self.mask.edit_areas(&editing.edit);
                // A slot has ended since the edit began, so a cell is new or a removal is dated one block later.
                self.are_areas_due = self.mask.areas() != &editing.change.areas;
                // What was learned in a removed area must be gone from the store too before the mark is.
                (self.due, self.is_urgent) = (Due::AtSlotEnd, true);
                self.save();
            }
            Err(MaskError::NotKnownYet) => self.unsure = Some(editing.change),
            Err(_) => {}
        }
        Some(Ended::new(editing.answer, result))
    }

    fn loaded(&mut self, stored: Known) {
        if self.knows_learned {
            self.restore(stored.areas, MotionMask::reread_areas, Due::AtSlotEnd);
            let mask = self.text(Mode::Day);
            tracing::info!(camera = %self.camera, mask, "the areas drawn by hand were read again");
            return;
        }
        self.knows_learned = true;
        let learned = match stored.learned {
            Ok(None) => None,
            Ok(Some(bytes)) => MotionMask::from_bytes(&bytes)
                .inspect_err(|error| self.damaged(error))
                .ok(),
            Err(error) => {
                self.damaged(&error);
                None
            }
        };
        let is_stored = learned.is_some();
        if let Some(mask) = learned {
            self.mask = mask;
            self.due = Due::No;
        }
        self.restore(stored.areas, MotionMask::restore_areas, Due::AtStop);
        let cells = |mode| self.mask.area(mode).len();
        tracing::info!(
            camera = %self.camera,
            is_stored,
            day_cells = cells(Mode::Day),
            infrared_cells = cells(Mode::Infrared),
            mask_by_day = self.text(Mode::Day),
            mask_in_infrared = self.text(Mode::Infrared),
            "usual motion known at the start"
        );
    }

    /// Takes the areas as they are stored, with `put`. If they are not the same after that they are `due`.
    fn restore(
        &mut self,
        areas: Result<UserAreas, String>,
        put: fn(&mut MotionMask, UserAreas) -> bool,
        due: Due,
    ) {
        let unsure = self.unsure.take();
        self.permission = match areas {
            Ok(areas) => {
                if let Some(change) = unsure.filter(|change| change.areas == areas) {
                    change.log();
                }
                if put(&mut self.mask, areas) {
                    self.are_areas_due = true;
                    self.due = self.due.max(due);
                }
                Permission::Used
            }
            Err(reason) => {
                tracing::warn!(
                    camera = %self.camera,
                    reason,
                    "the areas drawn by hand cannot be read, and some may be locked, so nothing is filtered for this camera; use the version that wrote them, or `camera learn-again`"
                );
                Permission::Unused(Why::AreasUnreadable)
            }
        };
    }

    fn damaged(&self, error: &dyn std::error::Error) {
        tracing::warn!(
            camera = %self.camera,
            error = %error,
            "the stored motion mask cannot be used; the camera learns again"
        );
    }

    fn not_saved(&mut self, error: &StoreError) {
        let now = Instant::now();
        let is_told = |at| now.saturating_duration_since(at) < REPEAT;
        let text =
            "what is learned was not saved; it is kept in memory and tried again in 5 minutes";
        if self.warned.is_some_and(is_told) {
            tracing::debug!(camera = %self.camera, error = %error, "{text}");
        } else {
            self.warned = Some(now);
            tracing::warn!(camera = %self.camera, error = %error, "{text}");
        }
    }

    /// Saves what is still due, for a stop that ends at `deadline`. The events are stored by then.
    pub(super) async fn finish(mut self, deadline: Instant) {
        // Somebody was told, or will read, that it is stored; and the last save must have its marks.
        if self.editing.is_some() {
            let end = Editing::end(&mut self.editing);
            let Ok(result) = tokio::time::timeout_at(deadline, end).await else {
                if let Some(editing) = &self.editing {
                    editing.change.has_no_answer(&StoreError::Unfinished);
                }
                return self.lost("a change of the areas did not end in time");
            };
            let _ = self.take(Ok(Done::Edited(result))); // nobody listens any more
        }
        if self.permission == Permission::Loading {
            // What is stored is better than what was learned since. The job is the read, and a save if there is another one.
            let has_more = self.due > Due::No || self.job.len() > 1;
            if self.knows_learned && has_more {
                self.lost(NOT_KNOWN);
            }
            return;
        }
        // A save on its way ends first, or it could replace the newer one.
        while !self.job.is_empty() && self.permission != Permission::Loading {
            let Ok(done) = tokio::time::timeout_at(deadline, self.job()).await else {
                return self.lost("a save did not end in time");
            };
            self.take(done);
        }
        if self.permission == Permission::Loading {
            return self.lost(NOT_KNOWN);
        }
        let Some(place) = self.home.take().filter(|_| self.due > Due::No) else {
            return;
        };
        if deadline.saturating_duration_since(Instant::now()) < LAST_START {
            return self.lost("there was no time left");
        }
        let areas = self.take_areas();
        let save = place.save_last(areas, self.mask.to_bytes());
        match tokio::time::timeout_at(deadline, save).await {
            Ok(Ok(())) => {
                tracing::debug!(camera = %self.camera, "what is learned was saved at the stop");
            }
            Ok(Err(error)) => self.lost(&error.to_string()),
            Err(_) => self.lost("the save did not end in time"),
        }
    }

    fn lost(&self, reason: &str) {
        tracing::warn!(
            camera = %self.camera,
            reason,
            "what was learned since the last save is lost; the next start goes on from there"
        );
    }
}

/// What the caller of an edit hears of it.
fn refusal(error: &StoreError) -> MaskError {
    match error {
        StoreError::OtherView => MaskError::OtherView,
        StoreError::Overtaken | StoreError::Index(IndexError::OutdatedAreas { .. }) => {
            MaskError::Outdated
        }
        StoreError::Index(IndexError::CorruptMaskRow { .. }) => MaskError::AreasUnreadable,
        StoreError::Unfinished | StoreError::Index(IndexError::CommitFailed { .. }) => {
            MaskError::NotKnownYet
        }
        StoreError::EventsFirst
        | StoreError::NoTurn
        | StoreError::Stopping
        | StoreError::InUse
        | StoreError::AreasNotKnown
        | StoreError::Index(_) => MaskError::Unavailable,
    }
}

/// Reads what is stored, however long it takes. It is logged once that this does not work, and once more when it does.
async fn load(camera: CameraId, place: Place) -> Done {
    let (mut wait, mut failures) = (FIRST_RETRY, 0_u32);
    loop {
        match place.load().await {
            Ok(stored) => {
                if failures > 0 {
                    tracing::info!(camera = %camera, failures, "the stored motion mask was read at last");
                }
                return Done::Loaded(Some(Box::new(stored)));
            }
            Err(StoreError::OtherView) => return Done::Loaded(None),
            Err(error) if failures == 0 => tracing::warn!(
                camera = %camera,
                error = %error,
                "the stored motion mask could not be read; nothing is filtered for this camera until it is"
            ),
            Err(error) => {
                tracing::debug!(camera = %camera, error = %error, "the stored motion mask could not be read again");
            }
        }
        failures = failures.saturating_add(1);
        tokio::time::sleep(wait).await;
        wait = wait.saturating_mul(2).min(LONGEST_RETRY);
    }
}
