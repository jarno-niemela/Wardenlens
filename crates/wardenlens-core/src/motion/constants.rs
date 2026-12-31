//! Every number of the method, in one place. All come from ADR 0017 section 3,
//! except where a comment says otherwise. They describe pictures, not a site, so
//! none of them is configurable (ADR 0017 section 9, ARCH-7). Counts of frames
//! assume 5 frames per second (section 3, "frame rate, size").

/// Width of a frame in pixels. Section 3, "frame rate, size".
pub const FRAME_WIDTH: usize = 320;
/// Height of a frame in pixels. Section 3, "frame rate, size".
pub const FRAME_HEIGHT: usize = 240;
/// Pixels of a frame, which is also the bytes of its luma plane.
pub(super) const PIXELS: usize = FRAME_WIDTH * FRAME_HEIGHT;
/// Bytes of a yuv420p frame: luma, then U and V at a quarter of the size each.
/// Section 2, "output".
pub const FRAME_BYTES: usize = PIXELS + PIXELS / 2;

/// Side of a square cell in pixels. Section 3, "cell".
pub(super) const CELL_SIDE: usize = 10;
/// Cells in a row of the grid. Section 3, "cell".
pub(super) const COLUMNS: usize = FRAME_WIDTH / CELL_SIDE;
/// Rows of the grid. Section 3, "cell".
pub(super) const ROWS: usize = FRAME_HEIGHT / CELL_SIDE;
/// Cells of the grid (768). Section 3, "cell".
pub const CELLS: u32 = 768;
/// Pixels of a cell (100). Section 3, "cell".
pub(super) const CELL_PIXELS: u64 = 100;

/// A pixel has changed when it differs from the background by more grey levels
/// than this, after the median correction. Section 3, first paragraph.
pub(super) const PIXEL_CHANGE: f32 = 10.0;
/// Changed pixels from which a cell is active. Section 3, "cell".
pub(super) const ACTIVE_PIXELS: u8 = 20;
/// Share of the difference the background takes over per frame while it
/// settles. Section 3, "`r`".
pub(super) const SETTLING_RATE: f32 = 0.2;
/// The same afterwards. Section 3, "`r`".
pub(super) const STEADY_RATE: f32 = 0.03;

/// The census compares a pixel with its 8 neighbours at this distance. So this many
/// pixels at the border of the picture never move. ADR 0019 section 2, "Census".
pub(super) const CENSUS_REACH: usize = 3;
/// A neighbour is brighter or darker than a black pixel if it differs by more grey
/// levels than this. ADR 0019 section 2, "Census", `e`.
pub(super) const CENSUS_BAND: f32 = 6.0;
/// By how much that band grows with each grey level of the pixel. ADR 0019 section
/// 2, "Census", `e`.
pub(super) const CENSUS_BAND_GROWTH: f32 = 0.04;
/// Neighbours that must have changed for a pixel to move. ADR 0019 section 2,
/// "Census".
pub(super) const CENSUS_NEIGHBOURS: u8 = 2;

/// A background level below this counts as black. Not from the ADR and without
/// effect on a result: it only keeps a fade to black from reaching subnormal
/// numbers, which are slow to compute with.
pub(super) const NEGLIGIBLE_LEVEL: f32 = 1e-30;

/// Frames without a valid result after a start, gap or size change. Section 3,
/// "warm-up".
pub(super) const WARM_UP_FRAMES: u8 = 25;
/// Frames after a light step or mode change in which the background settles.
/// Section 3, "warm-up".
pub(super) const SETTLING_FRAMES: u8 = 15;
/// More active cells than this in one frame are a light step. Section 3,
/// "light step".
pub(super) const LIGHT_STEP_CELLS: u32 = 384;
/// More active cells than this are a wide change. Section 3, "wide change".
pub(super) const WIDE_CHANGE_CELLS: u32 = 115;

/// Mean distance of U and V from 128 up to which a picture is infrared.
/// Section 3, "infrared".
pub(super) const INFRARED_CHROMA: u32 = 1;
/// Mean distance of U and V from 128 from which it is day. Section 3,
/// "infrared".
pub(super) const DAY_CHROMA: u32 = 2;
/// Standard deviation of the cell means below which a picture is plain.
/// Section 3, "plain picture".
pub(super) const PLAIN_DEVIATION: u64 = 5;
/// Mean below which a picture is plain. Section 3, "plain picture".
pub(super) const PLAIN_MEAN: u64 = 20;

/// Place of the 5th percentile among the 768 cell means in rising order,
/// counted from 0: the nearest rank, `768 * 0.05 = 38.4` rounded up, is the
/// 39th. ADR 0019 section 3, "blind picture".
pub(super) const SPREAD_LOW_RANK: usize = 38;
/// The same for the 95th: `768 * 0.95 = 729.6`, so the 730th. ADR 0019
/// section 3, "blind picture".
pub(super) const SPREAD_HIGH_RANK: usize = 729;

/// Blobs this many frames apart can still belong to one track. Section 3,
/// "Track".
pub(super) const TRACK_REACH_FRAMES: usize = 3;
/// A track without a blob for more frames than this has ended. Section 3,
/// "Track".
pub(super) const TRACK_PAUSE_FRAMES: u64 = 2;

/// A longer step than this in media or arrival time starts a new warm-up.
/// Section 2, "gap".
pub(super) const LONGEST_STEP_MS: u64 = 1000;
