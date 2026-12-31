//! Synthetic pictures for the tests.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::constants::{FRAME_BYTES, FRAME_WIDTH, PIXELS};
use super::frame::Frame;
use super::grid::{Cell, CellSet};

/// A small generator, so that every run draws the same noise.
#[derive(Debug, Clone)]
pub(super) struct Dice(u32);

impl Dice {
    pub(super) const fn new(seed: u32) -> Self {
        Self(seed)
    }

    /// A number below `sides`.
    pub(super) fn roll(&mut self, sides: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) % sides
    }
}

/// An owned yuv420p picture. Without colour it is an infrared one.
#[derive(Debug, Clone)]
pub(super) struct Picture(Vec<u8>);

impl Picture {
    pub(super) fn flat(level: u8) -> Self {
        let mut bytes = vec![level; PIXELS];
        bytes.resize(FRAME_BYTES, 128);
        Self(bytes)
    }

    /// Bricks with a fine pattern, between 80 and 131.
    pub(super) fn wall() -> Self {
        let mut picture = Self::flat(0);
        for (at, value) in picture.0[..PIXELS].iter_mut().enumerate() {
            let (x, y) = (at % FRAME_WIDTH, at / FRAME_WIDTH);
            let brick = (x / 40 + y / 30) % 2 * 29;
            *value = u8::try_from(80 + (x * 7 + y * 3) % 23 + brick).unwrap();
        }
        picture
    }

    /// What `level` gives for each place, from its column and row.
    pub(super) fn painted(level: impl Fn(usize, usize) -> usize) -> Self {
        let mut picture = Self::flat(0);
        for (at, value) in picture.0[..PIXELS].iter_mut().enumerate() {
            *value = u8::try_from(level(at % FRAME_WIDTH, at / FRAME_WIDTH)).unwrap();
        }
        picture
    }

    /// Fills the part of a rectangle that is inside the picture.
    pub(super) fn fill(&mut self, x: usize, y: usize, width: usize, height: usize, level: u8) {
        let (lines, _) = self.0[..PIXELS].as_chunks_mut::<FRAME_WIDTH>();
        for line in lines.iter_mut().skip(y).take(height) {
            for value in line.iter_mut().skip(x).take(width) {
                *value = level;
            }
        }
    }

    pub(super) fn fill_cells(&mut self, cells: &CellSet, level: u8) {
        for cell in cells.iter() {
            let (x, y) = (usize::from(cell.column()), usize::from(cell.row()));
            self.fill(x * 10, y * 10, 10, 10, level);
        }
    }

    pub(super) fn brighter(&self, change: i8) -> Self {
        let mut picture = self.clone();
        for value in &mut picture.0[..PIXELS] {
            *value = value.checked_add_signed(change).unwrap();
        }
        picture
    }

    /// Adds -3 to 3 levels to every pixel.
    pub(super) fn noisy(&self, dice: &mut Dice) -> Self {
        let mut picture = self.clone();
        for value in &mut picture.0[..PIXELS] {
            let noise = u8::try_from(dice.roll(7)).unwrap();
            *value = value.saturating_add(noise).saturating_sub(3);
        }
        picture
    }

    pub(super) fn with_chroma(mut self, value: u8) -> Self {
        self.0[PIXELS..].fill(value);
        self
    }

    /// Colours whose distances from 128 add up to `sum`.
    pub(super) fn with_chroma_distance(mut self, mut sum: usize) -> Self {
        let samples = FRAME_BYTES - PIXELS;
        let each = u8::try_from(sum / samples).unwrap();
        sum %= samples;
        for (at, value) in self.0[PIXELS..].iter_mut().enumerate() {
            *value = 128 + each + u8::from(at < sum);
        }
        self
    }

    pub(super) fn frame(&self) -> Frame<'_> {
        Frame::try_from(self.0.as_slice()).unwrap()
    }
}

/// The cells of a rectangle.
pub(super) fn block(column: u8, row: u8, width: u8, height: u8) -> CellSet {
    (row..row + height)
        .flat_map(|row| (column..column + width).filter_map(move |column| Cell::new(column, row)))
        .collect()
}

pub(super) fn union(sets: &[CellSet]) -> CellSet {
    sets.iter().flat_map(CellSet::iter).collect()
}
