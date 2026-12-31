//! Every number of the rules, in one place. All come from ADR 0019 section 3.
//! They describe pictures, not a site, so none of them is configurable (ARCH-7).

/// Counted frames that are looked at for a start. "Start".
pub(super) const WINDOW: usize = 5;
/// Moving ones among them that start an event. "Start".
pub(super) const START_FRAMES: usize = 3;
/// Quiet frames that end it (2 s). "End".
pub(super) const QUIET_FRAMES: u32 = 10;
/// Frames without movement after which an event ends although fewer than
/// [`QUIET_FRAMES`] were quiet (5 s). "No end in sight".
pub(super) const STILL_FRAMES: u32 = 25;
/// Time without a frame that is lost video. "No statement".
pub(super) const SILENCE_MS: u64 = 2_000;

/// A picture is blind below this spread, in hundredths of a grey level. "Blind
/// picture".
pub(in crate::motion) const BLIND_SPREAD: u16 = 500;
/// From this spread on a blind camera sees again. "Blind picture".
pub(in crate::motion) const CLEAR_SPREAD: u16 = 600;
/// Blind frames after which the camera counts as blind (5 s). "Blind picture".
pub(super) const BLIND_FRAMES: u32 = 25;
/// Equal pictures in a row that are a stuck stream (60 s). "Frozen picture".
pub(super) const FROZEN_FRAMES: u32 = 300;

/// Starts at once. "Limit per hour".
pub(super) const MOST_STARTS: u64 = 10;
/// Time after which there is one more. "Limit per hour".
pub(super) const START_EVERY_MS: u64 = 120_000;
