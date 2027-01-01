//! Cell activity: what moves in the picture of a camera (ADR 0017 section 3).
//!
//! [`MotionAnalyser`] takes the decoded frames of one camera, 5 per second, in
//! order. For each it says which cells of a 32x24 grid changed, whether the
//! light of the whole picture changed, whether the camera is in infrared, and
//! which [tracks](TrackId) the active cells belong to. The module is pure: the
//! frame times are inputs, and after [`MotionAnalyser::new`] nothing is
//! allocated. The same frames and times always give the same reports.
//!
//! It is a [`Detector`] with the [running average](Average). How the active
//! cells are found is up to a [`Method`], as the [`Difference`] to the two
//! frames before or the [`Census`] of the texture; the rest is the same for all of
//! them and is in the [`Analyser`] (ADR 0019 section 1).
//!
//! A report is an [`Activity`]: a frame of the warm-up carries no cells, so it
//! cannot be mistaken for a frame in which nothing moved.
//!
//! # What later parts get from here
//!
//! * **Learned mask ([`MotionMask`], section 4):** the mode of each frame. Compared from report
//!   to report it shows every mode change, also one in a warm-up or over a gap,
//!   which is no [`StepCause::ModeChange`]. Which frames count as analysed time
//!   ([`Activity::Valid`]) and which do not train ([`ValidFrame::is_settling`]);
//!   the cells and the size of each blob with its track; first and last frame of
//!   a track, for chains.
//! * **Rules against the mask (section 5: R0, R1, R2, R4):** blobs with their
//!   track per frame, wide changes and plain pictures. Only
//!   [`Activity::WarmingUp`] is a missing frame; a light step is a seen one.
//! * **Streaks and light changes (section 5: R3, R5; not built yet, the judge
//!   takes both for doubt):** the end of each track
//!   with its first frame, the light steps with their cause, and the mode.
//!
//! Their tests can make reports without pictures, with the `for_test`
//! constructors of the `test-support` feature.
//!
//! Not here: the history of a track. The analyser remembers only the 3 frames
//! it needs to continue tracks. The mask and the rules keep different things for
//! different times (a slot of 300 s, a look-back of 3 s), so each accumulates
//! its own per [`TrackId`] and adds two together when a [`JoinedTracks`] says so.
//!
//! [`MotionMask`] is the first of them. It learns from the reports in which
//! places the picture usually moves (ADR 0017 section 4). [`MotionJudge`] is the
//! second. It compares the frames around an event with the mask and says whether
//! the event is a false alarm (section 5).
//!
//! [`UserAreas`] are what a user adds to the mask, removes from it or locks. The mask
//! keeps them, so all that use it obey them.
//!
//! [`MotionMasks`] is the port of the page that shows the mask and changes them.
//!
//! [`MotionRules`] raise events instead of judging them: for a camera that has no
//! motion events of its own, they say when a movement starts and ends (ADR 0019
//! section 3).
//!
//! [`MotionSettings`] are what a user can choose per camera (ADR 0019 section 6).

mod activity;
mod analyser;
mod areas;
mod average;
mod background;
mod census;
mod check_sum;
mod constants;
mod difference;
mod frame;
mod grid;
mod mask;
mod masks;
#[cfg(test)]
mod masks_tests;
mod median;
mod method;
mod picture;
mod rules;
mod settings;
mod smooth;
mod track;
mod verdict;

#[cfg(test)]
mod analyser_tests;
#[cfg(test)]
mod census_tests;
#[cfg(test)]
mod detector_tests;
#[cfg(test)]
mod difference_tests;
#[cfg(test)]
mod eyes;
#[cfg(test)]
mod method_tests;
#[cfg(test)]
mod prototype_tests;
#[cfg(test)]
mod reference_814;
#[cfg(test)]
mod scene;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod track_tests;

pub use activity::{Activity, KeptReport, LightStep, Report, StepCause, ValidFrame};
pub use analyser::{Analyser, Detector, MotionAnalyser, Pending};
pub use areas::{
    AREAS_BYTES, AREAS_BYTES_NOT_WATCHED, AreaMark, AreasBytesError, AreasEdit, AreasEditError,
    FilterSwitch, UserAreas,
};
pub use average::Average;
pub use census::Census;
pub use constants::{CELLS, FRAME_BYTES, FRAME_HEIGHT, FRAME_WIDTH};
pub use difference::Difference;
pub use frame::{Frame, FrameSizeError, FrameTime};
pub use grid::{Cell, CellSet};
pub use mask::{
    Blocked, LearnedArea, LearningProgress, MASK_BYTES, MaskBytesError, ModeProgress, MotionMask,
    Passing, SlotEnd, Untrained,
};
pub use masks::{
    EditableAreas, MaskEdit, MaskEffect, MaskError, MaskState, MaskView, MotionMasks, NotAnalysed,
};
pub use method::{Method, Order};
pub use picture::Mode;
pub use rules::{MotionRules, MotionSignal, NotWatching, Reports, Sensitivity, Watch};
pub use settings::{
    BuiltDevice, BuiltMethod, CameraMotion, ChannelFault, Detection, DetectorChoice, Fallback,
    MotionDetect, MotionDevice, MotionMethod, MotionSettings, MotionSettingsEdit, Setting,
};
pub use smooth::Smooth;
pub use track::{Blob, EndedTrack, JoinedTracks, TrackId};
pub use verdict::{ANALYSIS_DELAY_MS, Finding, Judgement, MaskUse, MotionJudge, RaisedBy};
