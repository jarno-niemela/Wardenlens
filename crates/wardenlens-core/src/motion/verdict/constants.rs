//! Every number of the judge, in one place. All come from ADR 0017 section 5,
//! except where a comment says otherwise. They describe pictures, not a site, so
//! none of them is configurable (ADR 0017 section 9, ARCH-7).

/// Frames before the start of an event that belong to it (3 s). "The judge sees".
pub(super) const LOOK_BACK_FRAMES: u64 = 15;
/// Frames of a track that must show the same for R1, R2 and R4, and frames with motion where
/// nobody watches.
pub(super) const TRACK_FRAMES: usize = 3;
/// Cells of a track outside the mask that count for R1.
pub(super) const OUTSIDE_CELLS: u32 = 2;
/// Cells of a track inside the mask that count for R4, and cells that are not watched and must move in a
/// frame for `NotWatched`. Fewer for an event that only the analysis raised, if it is that sensitive
/// (ADR 0019 section 4).
pub(super) const INSIDE_CELLS: u32 = 2;
/// A blob is much larger than usual (R2) above this many times the usual size,
pub(super) const LARGER_TIMES: f64 = 2.0;
/// and above the usual size and this many cells.
pub(super) const LARGER_CELLS: f64 = 6.0;
/// Cells of a track outside the mask, in one frame, that are doubt (R0).
pub(super) const DOUBT_CELLS: u32 = 3;
/// Frames with cells outside the mask that are doubt (R0)
pub(super) const DOUBT_FRAMES: usize = 3;
/// when they lie within this many (5 s).
pub(super) const DOUBT_WINDOW: u64 = 25;
/// Frames with cells outside the mask, anywhere in an event, that are doubt (R0).
pub(super) const DOUBT_FRAMES_OF_EVENT: usize = 5;

/// Frames up to lost video that must all be there, without a cell outside the mask or
/// anything larger than usual, for complete evidence (5 s, ADR 0019 section 4). They
/// belong to the event or to its look-back.
pub(super) const COMPLETE_FRAMES: u64 = 25;

/// The way of a track is remembered in this many parts,
pub(super) const WAY_PARTS: usize = 3;
/// each of this many frames (5 s). The last one is being filled, so a way counts
/// for 10 to 15 s. The slowest walker of the scenes, with 0.2 cells per frame, needs
/// 4 s for 4 cells, and 10 s are enough for one 2.5 times slower. Longer only makes
/// more events doubtful after somebody went through a cloth that never rests.
pub(super) const WAY_PART_FRAMES: u64 = 25;

/// Cells of the area above which the judge filters nothing: a quarter of the
/// picture. Section 5, "A mask that covers too much".
pub(super) const LARGEST_AREA_CELLS: u32 = 192;

/// A frame can show what happened up to this long before it arrived. So an event is
/// judged once a frame has arrived that is at most this much older than its open,
/// and until one has arrived that is this much later than its close: 2 frames, the
/// delay of the analysis (`LAG` of the prototype in
/// `spikes/video-analysis/rules.py`).
pub const ANALYSIS_DELAY_MS: u64 = 400;
/// Frames whose arrival is remembered, to find where an event began (45 s). Not
/// from the ADR: an event waits up to 40 s for a token of the engine (ADR 0007
/// section 4, rule 7), and the rest is reserve.
pub(super) const KEPT_ARRIVALS: usize = 225;
/// Events judged at a time. Not from the ADR: one is open, and the engine keeps
/// at most 14 closed ones for a late verdict.
pub(super) const MOST_EVENTS: usize = 15;
/// Events that are judged to the end and that lost video could still show: as long as
/// the engine keeps them. It keeps at most 14.
pub(super) const MOST_SETTLED: usize = 14;
