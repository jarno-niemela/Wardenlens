//! One slot of 5 minutes: which cells were hit in it (ADR 0017 section 4).
//!
//! Whether a track trains is known only when nothing can continue it any more,
//! or at the end of the slot. Until then it is kept here with its own cells.

use super::super::activity::ValidFrame;
use super::super::constants::{COLUMNS, ROWS, TRACK_REACH_FRAMES};
use super::super::grid::{Cell, CellSet, PerCell};
use super::super::track::{EndedTrack, JoinedTracks, TrackId};
use super::cause::{Blocked, Blockers, Passing};
use super::constants::{
    CHAIN_FRAMES, CHAIN_PAUSE_FRAMES, CHAIN_REACH, HIT_FRAMES, HIT_WINDOWS, SPEED_FRAMES,
};
use super::way::{Centre, Edges, Extent, Sample, Way, is_ahead};

/// The most tracks at a time, those that wait for a continuation included. A
/// picture with more teaches nothing about its slot. Heavy rain, with 28 drops
/// of 4 cells in every frame, stays below it.
pub(super) const MOST_TRACKS: usize = 128;

/// For each cell the largest blob that hit it, or 0.
pub(super) type Hits = PerCell<u8>;

/// What was active in the running slot.
#[derive(Debug, Clone)]
struct Marks {
    /// Bit `n` is the window number `n` of the slot.
    windows: PerCell<u32>,
    /// The largest blob on the cell.
    peaks: PerCell<u8>,
    /// Cells that were crossed, before they are grown.
    crossed: CellSet,
}

impl Marks {
    const NONE: Self = Self {
        windows: [[0; COLUMNS]; ROWS],
        peaks: [[0; COLUMNS]; ROWS],
        crossed: CellSet::EMPTY,
    };

    fn add(&mut self, other: &Self) {
        let windows = self.windows.as_flattened_mut().iter_mut();
        for (own, new) in windows.zip(other.windows.as_flattened()) {
            *own |= new;
        }
        let peaks = self.peaks.as_flattened_mut().iter_mut();
        for (own, &new) in peaks.zip(other.peaks.as_flattened()) {
            *own = new.max(*own);
        }
        self.crossed.add(&other.crossed);
    }

    fn mark(&mut self, cell: Cell, window: u32, size: u8) {
        let (row, column) = (usize::from(cell.row()), usize::from(cell.column()));
        if let Some(windows) = self.windows.get_mut(row).and_then(|r| r.get_mut(column)) {
            *windows |= window;
        }
        if let Some(peak) = self.peaks.get_mut(row).and_then(|r| r.get_mut(column)) {
            *peak = size.max(*peak);
        }
    }
}

#[derive(Debug, Clone)]
struct Track {
    id: TrackId,
    /// Tracks of one chain have the same.
    chain: TrackId,
    first: u64,
    last: u64,
    last_centre: Centre,
    /// The edges in the first and in the last frame.
    first_edges: Edges,
    last_edges: Edges,
    /// It was looked for what this one continues.
    is_connected: bool,
    has_ended: bool,
    way: Way,
    /// All cells in this slot.
    cells: CellSet,
    marks: Marks,
}

impl Track {
    fn new(id: TrackId, first: u64) -> Self {
        Self {
            id,
            chain: id,
            first,
            last: first,
            last_centre: Centre { column: 0, row: 0 },
            first_edges: Edges::NONE,
            last_edges: Edges::NONE,
            is_connected: false,
            has_ended: false,
            way: Way::new(),
            cells: CellSet::EMPTY,
            marks: Marks::NONE,
        }
    }

    fn join(&mut self, other: &Self) {
        let later = other.first.saturating_sub(self.first);
        self.way
            .join(&other.way, u32::try_from(later).unwrap_or(u32::MAX));
        if later == 0 {
            self.first_edges = self.first_edges.with(other.first_edges);
        }
        self.cells.add(&other.cells);
        self.marks.add(&other.marks);
    }

    /// Whether `next` looks like this track seen again: after a pause, or in the
    /// next gap between posts while the rest of it is still in this one.
    fn continues_as(&self, next: &Self) -> bool {
        if next.first <= self.first
            || self.way.frames() < CHAIN_FRAMES
            || next.way.frames() < CHAIN_FRAMES
        {
            return false;
        }
        let to = next.way.first_centre();
        let pause = next.first.saturating_sub(self.last);
        if pause == 0 {
            let at = next.first.saturating_sub(self.first);
            let was = self.way.centre_at(u32::try_from(at).unwrap_or(u32::MAX));
            return is_near(was, to) || self.moves_towards(next);
        }
        // Until it has ended it can still go on by itself.
        self.has_ended
            && pause <= CHAIN_PAUSE_FRAMES
            && (is_near(self.last_centre, to)
                || (self.way.frames() >= SPEED_FRAMES && is_near(self.expected(pause), to))
                || self.moves_towards(next))
    }

    /// Whether `next` begins a short way ahead of where this track left. Of
    /// somebody behind a post only the edges tell how far he has come: the
    /// centre of the part that is seen moves less than he does.
    fn moves_towards(&self, next: &Self) -> bool {
        if !self.has_ended || self.last > next.last.saturating_add(CHAIN_PAUSE_FRAMES) {
            return false;
        }
        let (start, end) = (self.way.first_centre(), self.last_centre);
        let to = next.way.first_centre();
        let (own, other) = (self.last_edges, next.first_edges);
        (is_ahead((start.column, end.column), own.columns, other.columns)
            && end.row.abs_diff(to.row) <= CHAIN_REACH)
            || (is_ahead((start.row, end.row), own.rows, other.rows)
                && end.column.abs_diff(to.column) <= CHAIN_REACH)
    }

    /// Where the track would be `pause` frames after its end at the same speed.
    fn expected(&self, pause: u64) -> Centre {
        let start = self.way.first_centre();
        let along = |start: u16, end: u16| {
            let way = i64::from(end).saturating_sub(i64::from(start));
            let pause = i64::try_from(pause).unwrap_or(0);
            let time = i64::try_from(self.last.saturating_sub(self.first)).unwrap_or(i64::MAX);
            let further = way.saturating_mul(pause).checked_div(time).unwrap_or(0);
            let place = i64::from(end).saturating_add(further).max(0);
            u16::try_from(place).unwrap_or(u16::MAX)
        };
        Centre {
            column: along(start.column, self.last_centre.column),
            row: along(start.row, self.last_centre.row),
        }
    }

    /// Whether no track can continue this one any more. One that begins in the
    /// last frame of the pause needs its second frame to show that it does.
    fn is_settled(&self, now: u64) -> bool {
        let reach = u64::try_from(TRACK_REACH_FRAMES).unwrap_or(0);
        let wait = CHAIN_PAUSE_FRAMES.saturating_add(reach);
        self.has_ended
            && (self.way.frames() < CHAIN_FRAMES || now.saturating_sub(self.last) >= wait)
    }

    /// Decides by its own way whether the track trains. What it keeps from
    /// training is told to `blockers`.
    fn judge(&mut self, blockers: &mut Blockers) {
        let passing = self.way.passing();
        let is_short = self.way.frames() < HIT_FRAMES;
        if let Some(by) = passing {
            // A short track hits nothing, so only its way across is told.
            let windows = (!is_short).then_some(&self.marks.windows);
            blockers.add(by, windows, &self.cells);
        }
        if passing.is_some() || is_short {
            self.marks = Marks {
                crossed: passing.map_or(CellSet::EMPTY, |_| self.cells),
                ..Marks::NONE
            };
        }
    }
}

fn is_near(a: Centre, b: Centre) -> bool {
    a.column.abs_diff(b.column) <= CHAIN_REACH && a.row.abs_diff(b.row) <= CHAIN_REACH
}

/// The running slot.
#[derive(Debug, Clone)]
pub(super) struct Slot {
    tracks: Vec<Track>,
    /// Of the tracks that are done.
    marks: Marks,
    /// There were too many tracks to follow.
    is_crowded: bool,
    /// What passed, only to explain the slot. Boxed: it is 12 KB, and a mask is
    /// moved around.
    blockers: Box<Blockers>,
}

/// What a slot leads to.
pub(super) struct Finished {
    pub(super) hits: Hits,
    /// Whether it had too many tracks and hits nothing for that reason.
    pub(super) is_crowded: bool,
    pub(super) blocked: Option<Blocked>,
}

impl Slot {
    pub(super) fn new() -> Self {
        Self {
            tracks: Vec::with_capacity(MOST_TRACKS),
            marks: Marks::NONE,
            is_crowded: false,
            blockers: Box::new(Blockers::NONE),
        }
    }

    /// Forgets the slot and all tracks.
    pub(super) fn clear(&mut self) {
        self.tracks.clear();
        self.marks = Marks::NONE;
        self.is_crowded = false;
        *self.blockers = Blockers::NONE;
    }

    /// Adds a frame that lies in window number `window`. Cells that are `not_watched` are not
    /// hit, and what hits the others is as large as its watched part. But whether something only
    /// passes is seen on all of it.
    pub(super) fn observe(
        &mut self,
        number: u64,
        frame: &ValidFrame<'_>,
        window: u16,
        not_watched: &CellSet,
    ) {
        for join in frame.joined() {
            self.join(*join);
        }
        let blobs = frame.blobs();
        for (at, blob) in blobs.iter().enumerate() {
            let id = blob.track();
            if blobs.iter().take(at).any(|other| other.track() == id) {
                continue; // added with the first blob of the track
            }
            let Some(track) = self.track_mut(id, number) else {
                self.is_crowded = true;
                continue;
            };
            let mut sample = Sample::default();
            let mut edges = Edges::NONE;
            for blob in blobs.iter().filter(|blob| blob.track() == id) {
                let size = u8::try_from(blob.cells().len()).unwrap_or(u8::MAX);
                sample.add(blob.cells());
                edges.add(blob.cells());
                track.way.note_blob(size);
                track.cells.add(blob.cells());
                if !frame.is_settling() {
                    let window = 1_u32.checked_shl(u32::from(window)).unwrap_or(0);
                    let watched = blob.cells().difference(not_watched);
                    let size = u8::try_from(watched.len()).unwrap_or(u8::MAX);
                    for cell in watched.iter() {
                        track.marks.mark(cell, window, size);
                    }
                }
            }
            let at = number.saturating_sub(track.first);
            track.way.add(u32::try_from(at).unwrap_or(u32::MAX), sample);
            track.last = number;
            track.last_centre = sample.centre();
            track.last_edges = edges;
            if track.first == number {
                track.first_edges = edges;
            }
            if !track.is_connected && track.way.frames() >= CHAIN_FRAMES {
                track.is_connected = true;
                self.connect(id);
            }
        }
    }

    /// Takes the tracks that end with frame `now` and lets go of those that
    /// nothing can continue any more.
    pub(super) fn end_tracks(&mut self, ended: &[EndedTrack], now: u64) {
        for end in ended {
            let track = self.tracks.iter_mut().find(|track| track.id == end.id);
            if let Some(track) = track {
                track.has_ended = true;
                track.judge(&mut self.blockers);
                self.connect(end.id);
            }
        }
        let mut at = 0;
        while let Some(track) = self.tracks.get(at) {
            if !track.is_settled(now) || !self.release(at) {
                at = at.saturating_add(1);
            }
        }
    }

    /// Ends the slot and returns its hits. The tracks go on without their
    /// cells, but with what they did so far.
    pub(super) fn finish(&mut self) -> Finished {
        for at in 0..self.tracks.len() {
            if let Some(track) = self.tracks.get_mut(at)
                && !track.has_ended
            {
                track.judge(&mut self.blockers);
            }
            self.count(at);
        }
        for track in &mut self.tracks {
            track.cells = CellSet::EMPTY;
            track.marks = Marks::NONE;
        }
        let marks = core::mem::replace(&mut self.marks, Marks::NONE);
        let blockers = core::mem::replace(&mut *self.blockers, Blockers::NONE);
        let mut hits = [[0; COLUMNS]; ROWS];
        if core::mem::take(&mut self.is_crowded) {
            return Finished {
                hits,
                is_crowded: true,
                blocked: None,
            };
        }
        let crossed = marks.crossed.grown();
        let seen = marks.windows.as_flattened().iter();
        let seen = seen.zip(marks.peaks.as_flattened());
        let hits_in_order = hits.as_flattened_mut().iter_mut();
        for ((hit, (windows, &peak)), cell) in hits_in_order.zip(seen).zip(Cell::all()) {
            if windows.count_ones() >= HIT_WINDOWS && !crossed.contains(cell) {
                *hit = peak;
            }
        }
        Finished {
            blocked: blockers.blocked(&marks.windows, &hits),
            hits,
            is_crowded: false,
        }
    }

    /// The memory held, which stays the same.
    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        let tracks = self.tracks.capacity().saturating_mul(size_of::<Track>());
        size_of::<Self>()
            .saturating_add(size_of::<Blockers>())
            .saturating_add(tracks)
    }

    /// The track with this id, a new one if there is none; `None` when there is
    /// no room for it.
    fn track_mut(&mut self, id: TrackId, frame: u64) -> Option<&mut Track> {
        let known = self.tracks.iter().position(|track| track.id == id);
        let at = match known {
            Some(at) => at,
            None if self.tracks.len() < MOST_TRACKS => {
                self.tracks.push(Track::new(id, frame));
                self.tracks.len().saturating_sub(1)
            }
            None => return None,
        };
        self.tracks.get_mut(at)
    }

    fn join(&mut self, join: JoinedTracks) {
        let Some(at) = self.tracks.iter().position(|track| track.id == join.from) else {
            return;
        };
        let from = self.tracks.swap_remove(at);
        let into = self.tracks.iter_mut().find(|track| track.id == join.into);
        if let Some(into) = into {
            into.join(&from);
            let chain = into.chain;
            self.unite(from.chain, chain);
        }
    }

    /// Finds what this track continues and what continues it.
    fn connect(&mut self, id: TrackId) {
        for at in 0..self.tracks.len() {
            let own = self.tracks.iter().find(|track| track.id == id);
            if let (Some(own), Some(other)) = (own, self.tracks.get(at))
                && own.chain != other.chain
                && (own.continues_as(other) || other.continues_as(own))
            {
                let (from, into) = (own.chain, other.chain);
                self.unite(from, into);
            }
        }
    }

    fn unite(&mut self, from: TrackId, into: TrackId) {
        for track in &mut self.tracks {
            if track.chain == from {
                track.chain = into;
            }
        }
    }

    /// Lets go of a settled track: counts it if it is the last one of its
    /// chain, or gives it to another one that has ended too. Returns whether it
    /// could; a track that goes on is judged by its own way and takes nothing.
    fn release(&mut self, at: usize) -> bool {
        let Some(chain) = self.tracks.get(at).map(|track| track.chain) else {
            return false;
        };
        let mut has_others = false;
        let mut heir = None;
        for (n, track) in self.tracks.iter().enumerate() {
            if n != at && track.chain == chain {
                has_others = true;
                heir = heir.or(track.has_ended.then_some(track.id));
            }
        }
        if has_others && heir.is_none() {
            return false;
        }
        match heir {
            None => {
                self.count(at);
                self.tracks.swap_remove(at);
            }
            Some(heir) => {
                let track = self.tracks.swap_remove(at);
                if let Some(heir) = self.tracks.iter_mut().find(|track| track.id == heir) {
                    heir.way.widen(track.way.extent());
                    heir.cells.add(&track.cells);
                    heir.marks.add(&track.marks);
                }
            }
        }
        true
    }

    /// Adds a judged track to the slot. If its chain passes, so does it.
    fn count(&mut self, at: usize) {
        let Some(track) = self.tracks.get(at) else {
            return;
        };
        let chain = self.tracks.iter().filter(|t| t.chain == track.chain);
        let extent = chain.fold(Extent::EMPTY, |all, t| all.with(t.way.extent()));
        if extent.passes() {
            self.marks.crossed.add(&track.cells);
            self.blockers
                .add(Passing::Chain, Some(&track.marks.windows), &track.cells);
        } else {
            self.marks.add(&track.marks);
        }
    }
}
