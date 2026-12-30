//! The way of a track: where its centre was and how large it was, from its first
//! frame on, in fixed memory.

use super::super::grid::CellSet;
use super::cause::Passing;
use super::constants::{
    CENTRE_PARTS, DIRECTED_WAY, EDGE_REACH, LARGEST_USUAL_BLOB, MOVING_SWELL_TENTHS, MOVING_WAY,
    PASSING_WAY, SWELL_CELLS, SWELL_FRAMES, SWELL_TENTHS,
};

/// Samples kept. A way of up to this many frames is kept whole; of a longer one
/// every second, fourth, ... frame, but its [`Extent`] still counts them all.
const SAMPLES: usize = 64;

/// A place in the picture, in parts of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Centre {
    pub(super) column: u16,
    pub(super) row: u16,
}

/// The rectangle that holds all centres of a way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Extent {
    low: Centre,
    high: Centre,
}

impl Extent {
    /// Holds nothing; its way is 0.
    pub(super) const EMPTY: Self = Self {
        low: Centre {
            column: u16::MAX,
            row: u16::MAX,
        },
        high: Centre { column: 0, row: 0 },
    };

    pub(super) fn with(self, other: Self) -> Self {
        Self {
            low: Centre {
                column: self.low.column.min(other.low.column),
                row: self.low.row.min(other.low.row),
            },
            high: Centre {
                column: self.high.column.max(other.high.column),
                row: self.high.row.max(other.high.row),
            },
        }
    }

    fn with_centre(self, centre: Centre) -> Self {
        self.with(Self {
            low: centre,
            high: centre,
        })
    }

    /// How far the centre moved across or down, whichever is more.
    fn way(self) -> u16 {
        let columns = self.high.column.saturating_sub(self.low.column);
        columns.max(self.high.row.saturating_sub(self.low.row))
    }

    pub(super) fn passes(self) -> bool {
        self.way() >= PASSING_WAY
    }
}

/// The first and last column and row of what is seen of a track in one frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct Edges {
    pub(super) columns: (u8, u8),
    pub(super) rows: (u8, u8),
}

impl Edges {
    pub(super) const NONE: Self = Self {
        columns: (u8::MAX, 0),
        rows: (u8::MAX, 0),
    };

    pub(super) fn add(&mut self, blob: &CellSet) {
        let with = |(low, high): (u8, u8), at: u8| (low.min(at), high.max(at));
        for cell in blob.iter() {
            self.columns = with(self.columns, cell.column());
            self.rows = with(self.rows, cell.row());
        }
    }

    pub(super) fn with(self, other: Self) -> Self {
        let both = |a: (u8, u8), b: (u8, u8)| (a.0.min(b.0), a.1.max(b.1));
        Self {
            columns: both(self.columns, other.columns),
            rows: both(self.rows, other.rows),
        }
    }
}

/// Whether, along one axis, a track whose centre went from `start` to `end` and
/// whose edges are `own` in the end was on the way to `other`.
pub(super) fn is_ahead((start, end): (u16, u16), own: (u8, u8), other: (u8, u8)) -> bool {
    let distance = if end > start {
        other.0.checked_sub(own.1)
    } else {
        own.0.checked_sub(other.1)
    };
    end.abs_diff(start) >= DIRECTED_WAY && distance.is_some_and(|cells| cells <= EDGE_REACH)
}

/// The cells of a track in one frame, as sums. Without cells it is unused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Sample {
    /// The frame, counted from the first one of the way.
    at: u32,
    cells: u8,
    columns: u16,
    rows: u16,
}

impl Sample {
    /// Adds a blob of the same frame. A frame with blobs has at most 115 active
    /// cells, so the sums fit.
    pub(super) fn add(&mut self, blob: &CellSet) {
        for cell in blob.iter() {
            self.cells = self.cells.saturating_add(1);
            self.columns = self.columns.saturating_add(u16::from(cell.column()));
            self.rows = self.rows.saturating_add(u16::from(cell.row()));
        }
    }

    fn add_sample(&mut self, other: Self) {
        self.cells = self.cells.saturating_add(other.cells);
        self.columns = self.columns.saturating_add(other.columns);
        self.rows = self.rows.saturating_add(other.rows);
    }

    pub(super) fn centre(self) -> Centre {
        let mean = |sum: u16| {
            let parts = u32::from(sum).saturating_mul(u32::from(CENTRE_PARTS));
            let mean = parts.checked_div(u32::from(self.cells)).unwrap_or(0);
            u16::try_from(mean).unwrap_or(u16::MAX)
        };
        Centre {
            column: mean(self.columns),
            row: mean(self.rows),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Way {
    /// One sample per `stride` frames: the first one in which the track was seen.
    samples: [Sample; SAMPLES],
    stride: u32,
    /// Holds the centres that have no sample any more.
    folded: Extent,
    has_large_blob: bool,
}

impl Way {
    pub(super) const fn new() -> Self {
        Self {
            samples: [Sample {
                at: 0,
                cells: 0,
                columns: 0,
                rows: 0,
            }; SAMPLES],
            stride: 1,
            folded: Extent::EMPTY,
            has_large_blob: false,
        }
    }

    pub(super) fn note_blob(&mut self, size: u8) {
        self.has_large_blob |= size > LARGEST_USUAL_BLOB;
    }

    /// Adds what was seen `at` frames after the first one. Two samples of one
    /// frame become one, as if they had been one track from the start.
    pub(super) fn add(&mut self, at: u32, sample: Sample) {
        let sample = Sample { at, ..sample };
        loop {
            let place = at.checked_div(self.stride).unwrap_or(0);
            let place = usize::try_from(place).unwrap_or(usize::MAX);
            match self.samples.get_mut(place) {
                Some(kept) if kept.cells == 0 => *kept = sample,
                Some(kept) if kept.at == at => kept.add_sample(sample),
                Some(_) => self.folded = self.folded.with_centre(sample.centre()),
                None => {
                    self.halve();
                    continue;
                }
            }
            return;
        }
    }

    /// Makes room: of every two samples the first one stays.
    fn halve(&mut self) {
        self.stride = self.stride.saturating_mul(2);
        let old = core::mem::replace(&mut self.samples, [Sample::default(); SAMPLES]);
        for sample in old.into_iter().filter(|sample| sample.cells > 0) {
            self.add(sample.at, sample);
        }
    }

    /// Adds the way of a track that turned out to be the same one and began
    /// `later` frames after it.
    pub(super) fn join(&mut self, other: &Self, later: u32) {
        self.folded = self.folded.with(other.folded);
        self.has_large_blob |= other.has_large_blob;
        for sample in other.seen() {
            self.add(sample.at.saturating_add(later), sample);
        }
    }

    /// Makes the extent hold `other` too.
    pub(super) fn widen(&mut self, other: Extent) {
        self.folded = self.folded.with(other);
    }

    fn seen(&self) -> impl Iterator<Item = Sample> + '_ {
        self.samples.iter().copied().filter(|s| s.cells > 0)
    }

    /// The frames in which the track was seen. Exact up to [`SAMPLES`] frames
    /// after the first; later it is less, but at least 21, since a track is seen
    /// in one of every 3 frames.
    pub(super) fn frames(&self) -> usize {
        self.seen().count()
    }

    /// Where the track was in its first frame.
    pub(super) fn first_centre(&self) -> Centre {
        self.seen().next().unwrap_or_default().centre()
    }

    /// Where the track was `at` frames after its first one, or when it was last
    /// seen before.
    pub(super) fn centre_at(&self, at: u32) -> Centre {
        let before = self.seen().take_while(|sample| sample.at <= at);
        before.last().unwrap_or_default().centre()
    }

    pub(super) fn extent(&self) -> Extent {
        self.seen().fold(self.folded, |extent, sample| {
            extent.with_centre(sample.centre())
        })
    }

    /// Whether somebody or something goes through, comes near or is too large, and
    /// by which of these.
    pub(super) fn passing(&self) -> Option<Passing> {
        let extent = self.extent();
        if self.has_large_blob {
            Some(Passing::Size)
        } else if extent.passes() {
            Some(Passing::Movement)
        } else {
            let is_moving = extent.way() >= MOVING_WAY;
            self.swells(is_moving).then_some(Passing::Swelling)
        }
    }

    /// Whether the size at the end is another one than at the start.
    fn swells(&self, is_moving: bool) -> bool {
        let mut sizes = [0; SAMPLES];
        for (size, sample) in sizes.iter_mut().zip(self.seen()) {
            *size = sample.cells;
        }
        let frames = self.frames();
        let third = frames / 3;
        let median = |from: usize| {
            let mut part = sizes;
            let part = part.get_mut(from..from.saturating_add(third))?;
            part.sort_unstable();
            part.get(third / 2).copied()
        };
        let (Some(first), Some(last)) = (median(0), median(frames.saturating_sub(third))) else {
            return false;
        };
        let (small, large) = (first.min(last), first.max(last));
        let tenths = if is_moving {
            MOVING_SWELL_TENTHS
        } else {
            SWELL_TENTHS
        };
        frames >= SWELL_FRAMES
            && large >= SWELL_CELLS
            && u16::from(large).saturating_mul(10) >= u16::from(small).saturating_mul(tenths)
    }
}
