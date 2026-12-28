//! Every number of the learned mask, in one place. All come from ADR 0017
//! section 4, except where a comment says otherwise. They describe pictures, not
//! a site, so none of them is configurable (ADR 0017 section 9, ARCH-7).

/// Analysed frames of a slot: 300 s at 5 frames per second. "All times here".
pub(super) const SLOT_FRAMES: u16 = 1500;
/// Slots of an hour. "All times here".
pub(super) const HOUR_SLOTS: u8 = 12;
/// Hours of a block. "All times here".
pub(super) const BLOCK_HOURS: u8 = 8;

/// Frames of a window of 10 s. "Hit".
pub(super) const WINDOW_FRAMES: u16 = 50;
/// Different windows of a slot in which a cell must be active. "Hit".
pub(super) const HIT_WINDOWS: u32 = 4;
/// Frames a track needs before its cells can be hit. "Hit".
pub(super) const HIT_FRAMES: usize = 3;
/// Slots of an hour that must hit a cell. "Hour with motion".
pub(super) const MOTION_SLOTS: u8 = 3;
/// Blocks whose hours with motion are counted, the running one included.
/// "Hour with motion".
pub(super) const KEPT_BLOCKS: usize = 42;
/// Hours with motion a cell needs. "A cell enters".
pub(super) const LEARN_HOURS: u8 = 6;
/// Blocks between the first and the last of them. "A cell enters".
pub(super) const LEARN_APART: usize = 3;
/// Whole blocks without motion after which a cell leaves. "A cell leaves".
pub(super) const FORGET_BLOCKS: u8 = 90;

/// Parts of a cell in which centres are measured. Not from the ADR.
pub(in crate::motion) const CENTRE_PARTS: u16 = 256;
/// Way of a centre from which a track or chain passes, in parts of a cell (4
/// cells). "Passing track", "Chain".
pub(in crate::motion) const PASSING_WAY: u16 = 4 * CENTRE_PARTS;
/// A track with a larger blob than this passes. "Passing track".
pub(super) const LARGEST_USUAL_BLOB: u8 = 24;
/// Frames from which a change of size counts. "Passing track".
pub(super) const SWELL_FRAMES: usize = 9;
/// Cells the larger size must have. "Passing track".
pub(super) const SWELL_CELLS: u8 = 6;
/// Tenths by which the size must change (3 times). "Passing track".
pub(super) const SWELL_TENTHS: u16 = 30;
/// The same when the centre moved as well (1.7 times). "Passing track".
pub(super) const MOVING_SWELL_TENTHS: u16 = 17;
/// Way of the centre that counts as moved, in parts of a cell (2 cells).
/// "Passing track".
pub(super) const MOVING_WAY: u16 = 2 * CENTRE_PARTS;

/// Frames after the end of a track in which another one can continue it.
/// "Chain".
pub(super) const CHAIN_PAUSE_FRAMES: u64 = 15;
/// Distance over which it can, in parts of a cell. "Chain".
pub(super) const CHAIN_REACH: u16 = 3 * CENTRE_PARTS;
/// Frames a track needs to be part of a chain. "Chain".
pub(super) const CHAIN_FRAMES: usize = 2;
/// Frames a track needs before its speed tells where it went on. "Chain".
pub(super) const SPEED_FRAMES: usize = 3;
/// Way of the centre that shows a direction, in parts of a cell (half a cell).
/// "Chain".
pub(super) const DIRECTED_WAY: u16 = CENTRE_PARTS / 2;
/// Cells from the last edge of a track to the first edge of one that continues
/// it in its direction. "Chain".
pub(super) const EDGE_REACH: u8 = 5;
