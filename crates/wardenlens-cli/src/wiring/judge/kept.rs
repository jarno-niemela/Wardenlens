//! The mask of one camera and its way to the store and back (ADR 0017 section 4, #827).
//!
//! ```text
//! start: store --> Loading --> Used, or Unused when an area may be locked
//! slot ends --> due --> one job at a time --> store          stop: wait for the job, save what is still due
//! ```
//!
//! The judge owns this and is never held up: it only starts a job and looks later what became of it.
//! **In doubt nothing is filtered**: not before the stored state is known, and not when there are areas that cannot be read.
//! Nothing is saved before the stored state is known either, or an empty mask would replace what was learned in weeks.
//!
//! A mask has no clock in it. Its slots and hours count analysed video, so the time while the service is off does not count and
//! a step of the clock changes nothing.

use std::sync::LazyLock;
use std::time::Duration;

use tokio::task::{JoinError, JoinSet};
use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{MaskUse, Mode, MotionMask, Report, SlotEnd};
use wardenlens_index::Registration;

use super::store::{Areas, Masks, StoreError, Stored};

/// The wait before a mask that could not be read is read again. It doubles up to [`LONGEST_RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_mins(5);
/// The least time between two warnings of a camera that its mask was not saved.
const REPEAT: Duration = Duration::from_hours(1);
/// No save starts later than this before the end of the stop. One takes 2.5 s at most, and then the index has to close.
pub(super) const LAST_START: Duration = Duration::from_secs(3);

/// The mask that is used while the real one may not be.
static NOTHING: LazyLock<MotionMask> = LazyLock::new(MotionMask::new);

/// Whether the judge may use the mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Permission {
    /// What is stored is not known yet.
    Loading,
    Used,
    /// Not before the next start.
    Unused,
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
    Loaded(Option<Stored>),
    Saved(Result<(), StoreError>),
}

/// See the module documentation.
pub(super) struct Kept {
    camera: CameraId,
    mask: MotionMask,
    permission: Permission,
    /// Where it is saved; `None` when it is not, or no longer.
    home: Option<(Masks, Registration)>,
    /// The job on its way: one or none.
    job: JoinSet<Done>,
    due: Due,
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
        let permission = if let Some((masks, of)) = home.clone() {
            job.spawn(load(camera.clone(), masks, of));
            Permission::Loading
        } else {
            Permission::Used
        };
        Self {
            camera,
            mask,
            permission,
            home,
            job,
            due: Due::No,
            warned: None,
        }
    }

    /// The mask for the judge: an empty one as long as the real one may not filter.
    pub(super) fn usable(&self) -> &MotionMask {
        match self.permission {
            Permission::Used => &self.mask,
            Permission::Loading | Permission::Unused => &NOTHING,
        }
    }

    /// What is learned, whether it is used or not.
    pub(super) const fn mask(&self) -> &MotionMask {
        &self.mask
    }

    /// How the mask of this mode is used, for the log. Only an `active` one filters.
    pub(super) fn text(&self, mode: Mode) -> &'static str {
        match (self.permission, MaskUse::of(&self.mask, mode)) {
            (Permission::Loading, _) => "loading",
            (Permission::Unused, _) => "not_used",
            (Permission::Used, MaskUse::Active) => "active",
            (Permission::Used, MaskUse::TooLarge) => "too_large",
            (Permission::Used, _) => "learning",
        }
    }

    /// Learns from the report and saves the mask at the end of a slot if that is due.
    pub(super) fn observe(&mut self, report: &Report<'_>) -> Option<SlotEnd> {
        let end = self.mask.observe(report)?;
        let due = if end.should_save {
            Due::AtSlotEnd
        } else {
            Due::AtStop
        };
        self.due = self.due.max(due);
        if self.due == Due::AtSlotEnd
            && self.job.is_empty()
            && let Some((masks, of)) = self.home.clone()
        {
            self.due = Due::No;
            let learned = self.mask.to_bytes();
            self.job
                .spawn(async move { Done::Saved(masks.save(&of, learned).await) });
        }
        Some(end)
    }

    /// The end of the job on its way; never when there is none. Cancel-safe.
    pub(super) async fn job(&mut self) -> Result<Done, JoinError> {
        match self.job.join_next().await {
            Some(done) => done,
            None => std::future::pending().await,
        }
    }

    pub(super) fn take(&mut self, done: Result<Done, JoinError>) {
        match done {
            Ok(Done::Loaded(Some(stored))) => self.loaded(stored),
            Ok(Done::Saved(Ok(()))) => {}
            Ok(Done::Saved(Err(StoreError::Stopping))) => self.due = Due::AtSlotEnd,
            Ok(Done::Saved(Err(error @ StoreError::OtherView))) => {
                self.home = None;
                tracing::warn!(camera = %self.camera, error = %error, "what is learned of this camera is no longer saved");
            }
            Ok(Done::Saved(Err(error))) => {
                self.due = Due::AtSlotEnd;
                self.not_saved(&error);
            }
            Ok(Done::Loaded(None)) => {
                self.home = None;
                self.permission = Permission::Unused;
                tracing::warn!(
                    camera = %self.camera,
                    "the camera was removed or shows another view since the service started; nothing is filtered or saved for it until the next start"
                );
            }
            Err(error) if self.permission == Permission::Loading => {
                self.home = None;
                self.permission = Permission::Unused;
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
    }

    fn loaded(&mut self, stored: Stored) {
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
        self.permission = match stored.areas {
            Areas::None => Permission::Used,
            Areas::Unknown(reason) => {
                tracing::warn!(
                    camera = %self.camera,
                    reason,
                    "the areas drawn by hand cannot be read, and some may be locked; nothing is filtered for this camera"
                );
                Permission::Unused
            }
        };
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
        if self.permission == Permission::Loading {
            return; // what is stored is better than what was learned since
        }
        // A save on its way ends first, or it could replace the newer one.
        while !self.job.is_empty() {
            let Ok(done) = tokio::time::timeout_at(deadline, self.job()).await else {
                return self.lost("a save did not end in time");
            };
            self.take(done);
        }
        let Some((masks, of)) = self.home.take().filter(|_| self.due > Due::No) else {
            return;
        };
        if deadline.saturating_duration_since(Instant::now()) < LAST_START {
            return self.lost("there was no time left");
        }
        let save = masks.save_last(&of, self.mask.to_bytes());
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

/// Reads what is stored, however long it takes. It is logged once that this does not work, and once more when it does.
async fn load(camera: CameraId, masks: Masks, of: Registration) -> Done {
    let (mut wait, mut failures) = (FIRST_RETRY, 0_u32);
    loop {
        match masks.load(&of).await {
            Ok(stored) => {
                if failures > 0 {
                    tracing::info!(camera = %camera, failures, "the stored motion mask was read at last");
                }
                return Done::Loaded(Some(stored));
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
