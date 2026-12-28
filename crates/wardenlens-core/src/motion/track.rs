//! Tracks: blobs of active cells that follow each other from frame to frame.

use super::constants::{TRACK_PAUSE_FRAMES, TRACK_REACH_FRAMES, WIDE_CHANGE_CELLS};
use super::grid::CellSet;

/// The most blobs a frame can add: every active cell alone, in a frame that is
/// just not a wide change. Equal to `WIDE_CHANGE_CELLS` (a test checks it).
pub(super) const MOST_BLOBS: usize = 115;
/// The frames whose blobs are kept: the current one and those it can reach.
const KEPT_FRAMES: usize = TRACK_REACH_FRAMES + 1;
/// The most tracks at a time. Each has a blob in one of the kept frames.
pub(super) const MOST_TRACKS: usize = MOST_BLOBS * KEPT_FRAMES;

/// Names a track of one [`MotionAnalyser`](super::MotionAnalyser). Later tracks
/// have larger ids, and an id is never used again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackId(u64);

#[cfg(any(test, feature = "test-support"))]
impl TrackId {
    /// Any id, for tests of what follows tracks.
    #[must_use]
    pub const fn for_test(id: u64) -> Self {
        Self(id)
    }
}

/// Active cells that touch each other, diagonals included, in one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blob {
    cells: CellSet,
    track: TrackId,
}

impl Blob {
    /// The cells of the blob; never empty.
    pub const fn cells(&self) -> &CellSet {
        &self.cells
    }

    /// The track it belongs to. A track can have several blobs in a frame.
    pub const fn track(&self) -> TrackId {
        self.track
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Blob {
    /// A blob for tests of what follows tracks. It is not checked that the
    /// cells touch.
    #[must_use]
    pub const fn for_test(cells: CellSet, track: TrackId) -> Self {
        Self { cells, track }
    }
}

/// Two tracks turned out to be one: a blob touches both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinedTracks {
    /// The younger track. Its id is not reported again; all its blobs so far
    /// belong to `into`.
    pub from: TrackId,
    /// The older track, which goes on.
    pub into: TrackId,
}

/// A track that will get no more blobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndedTrack {
    /// The track.
    pub id: TrackId,
    /// The [frame number](super::Report::frame) of its first blob.
    pub first: u64,
    /// The frame number of its last blob.
    pub last: u64,
}

/// Puts the blobs of each frame into tracks. Its memory is fixed.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct Tracker {
    /// Blobs of the current frame, then of the ones before it.
    frames: [Vec<Blob>; KEPT_FRAMES],
    live: Vec<EndedTrack>,
    joined: Vec<JoinedTracks>,
    ended: Vec<EndedTrack>,
    next: u64,
}

impl Tracker {
    pub(super) fn new() -> Self {
        Self {
            frames: core::array::from_fn(|_| Vec::with_capacity(MOST_BLOBS)),
            live: Vec::with_capacity(MOST_TRACKS),
            joined: Vec::with_capacity(MOST_TRACKS),
            ended: Vec::with_capacity(MOST_TRACKS),
            next: 0,
        }
    }

    /// The memory held, in elements per list.
    #[cfg(test)]
    pub(super) fn capacities(&self) -> Vec<usize> {
        let frames = self.frames.iter().map(Vec::capacity);
        let tracks = [&self.live, &self.ended].map(Vec::capacity);
        frames
            .chain(tracks)
            .chain([self.joined.capacity()])
            .collect()
    }

    /// The blobs of the last observed frame.
    pub(super) fn blobs(&self) -> &[Blob] {
        let [current, ..] = &self.frames;
        current
    }

    /// The tracks that the last observed frame joined, in order.
    pub(super) fn joined(&self) -> &[JoinedTracks] {
        &self.joined
    }

    /// The tracks that ended with the last observed frame.
    pub(super) fn ended(&self) -> &[EndedTrack] {
        &self.ended
    }

    /// Ends every track: what comes next has another background.
    pub(super) fn end_all(&mut self) {
        for blobs in &mut self.frames {
            blobs.clear();
        }
        self.joined.clear();
        self.ended.clear();
        self.ended.append(&mut self.live);
    }

    /// Adds the active cells of frame number `frame`, the one after the last.
    /// A wide change passes time but adds no blobs.
    pub(super) fn observe(&mut self, frame: u64, active: &CellSet) {
        self.frames.rotate_right(1);
        let [current, ..] = &mut self.frames;
        current.clear();
        self.joined.clear();
        self.ended.clear();

        let mut left = *active;
        if is_wide_change(active) {
            left = CellSet::default();
        }
        while let Some(cells) = left.take_blob() {
            let track = self.track_of(&cells, frame);
            let [current, ..] = &mut self.frames;
            current.push(Blob { cells, track });
        }

        let ended = &mut self.ended;
        self.live.retain(|track| {
            let goes_on = frame.saturating_sub(track.last) <= TRACK_PAUSE_FRAMES;
            if !goes_on {
                ended.push(*track);
            }
            goes_on
        });
    }

    /// The track a new blob continues; joins them when there are several, and
    /// begins one when there is none.
    fn track_of(&mut self, cells: &CellSet, frame: u64) -> TrackId {
        let near = cells.grown();
        let mut found = None;
        while let Some(other) = self.neighbour(&near, found) {
            found = Some(match found {
                Some(track) => self.join(track, other),
                None => other,
            });
        }
        if let Some(id) = found {
            for track in self.live.iter_mut().filter(|track| track.id == id) {
                track.last = frame;
            }
            return id;
        }
        let id = TrackId(self.next);
        self.next = self.next.saturating_add(1);
        self.live.push(EndedTrack {
            id,
            first: frame,
            last: frame,
        });
        id
    }

    /// A track other than `known` with a blob in `near` in an earlier frame.
    /// (Blobs of the same frame never touch.)
    fn neighbour(&self, near: &CellSet, known: Option<TrackId>) -> Option<TrackId> {
        let [_, earlier @ ..] = &self.frames;
        earlier
            .iter()
            .flatten()
            .find(|blob| Some(blob.track) != known && blob.cells.intersects(near))
            .map(Blob::track)
    }

    /// Makes two tracks one and returns the id that stays.
    fn join(&mut self, a: TrackId, b: TrackId) -> TrackId {
        let (into, from) = (a.min(b), a.max(b));
        for blob in self.frames.iter_mut().flatten() {
            if blob.track == from {
                blob.track = into;
            }
        }
        // Ids rise with the first frame, so the older track keeps its `first`.
        // Its `last` is set by the caller: the current frame has a blob of it.
        self.live.retain(|track| track.id != from);
        self.joined.push(JoinedTracks { from, into });
        into
    }
}

/// More active cells than a person or a plant explains (ADR 0017 section 3).
pub(super) fn is_wide_change(active: &CellSet) -> bool {
    active.len() > WIDE_CHANGE_CELLS
}
