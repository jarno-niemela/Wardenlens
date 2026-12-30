//! The stored form of the user areas (ADR 0017 section 4, "Storage").
//!
//! | bytes | content |
//! |---|---|
//! | 0..3 | `WMA` |
//! | 3 | version, 1 |
//! | 4..8 | FNV-1a check sum of all other bytes |
//! | 8 | 1 when the filter is off, else 0 |
//! | 9..12 | zero |
//! | 12..20 | revision |
//! | 20..116 | added cells |
//! | 116..212 | locked cells |
//! | 212..308 | cells that are new by day |
//! | 308..404 | cells that are new in infrared |
//! | 404.. | 4 bytes per cell in reading order: 0, or 1 more than the block in which it was removed; with the highest bit if that removal has ended since the last edit |
//!
//! A set of cells has 4 bytes per row, and bit `n` is column `n`. All numbers are little
//! endian. Another version keeps the first 8 bytes and gets its own function beside
//! `read_version_1`; the store takes at most 4 KiB.

use thiserror::Error;

use super::super::check_sum::check_sum;
use super::super::grid::{CELL_SET_BYTES, Cell, CellSet};
use super::edit::has_two_marks;
use super::{FilterSwitch, UserAreas, at};

/// The length of the stored form in bytes.
pub const AREAS_BYTES: usize = 3_476;

const NAME: [u8; 3] = *b"WMA";
const VERSION: u8 = 1;
/// Marks the block of a removal that has ended. No camera is analysed for so many blocks.
const ENDED: u32 = 1 << 31;

/// Why bytes are not stored areas. **Each of them can hide a lock**, so it is not the
/// same as no areas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum AreasBytesError {
    /// The bytes do not begin like stored areas.
    #[error("not stored mask areas")]
    NotAreas,
    /// The areas were stored by another version of the program.
    #[error("stored mask areas have unknown version {0}")]
    UnknownVersion(u8),
    /// The length is not [`AREAS_BYTES`].
    #[error("stored mask areas have {0} bytes instead of {AREAS_BYTES}")]
    WrongLength(usize),
    /// The check sum does not match.
    #[error("stored mask areas are damaged: wrong check sum")]
    WrongCheckSum,
    /// The check sum matches, but no areas can have these values.
    #[error("stored mask areas have impossible values")]
    ImpossibleValue,
}

impl UserAreas {
    /// The stored form.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(AREAS_BYTES);
        body.extend([u8::from(self.filter == FilterSwitch::Off), 0, 0, 0]);
        body.extend(self.revision.to_le_bytes());
        for cells in [
            &self.added,
            &self.locked,
            &self.new_by_day,
            &self.new_in_infrared,
        ] {
            body.extend(cells.to_bytes());
        }
        for cell in Cell::all() {
            let block = at(&self.removed_in, cell).saturating_add(1).min(!ENDED);
            let value = if self.removed.contains(cell) {
                block
            } else if self.ended.contains(cell) {
                block | ENDED
            } else {
                0
            };
            body.extend(value.to_le_bytes());
        }
        let [a, b, c] = NAME;
        let head = [a, b, c, VERSION];
        let mut bytes = Vec::with_capacity(AREAS_BYTES);
        bytes.extend(head);
        bytes.extend(check_sum(&head, &body).to_le_bytes());
        bytes.extend(body);
        bytes
    }

    /// Reads the stored form. Whatever the bytes are, nothing larger than the areas is
    /// allocated.
    ///
    /// # Errors
    ///
    /// [`AreasBytesError`] when the bytes are damaged, of another version or no stored
    /// areas at all. A cell may be locked then, so nothing may be filtered.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AreasBytesError> {
        let Some((&[a, b, c, version], _)) = bytes.split_first_chunk() else {
            return Err(AreasBytesError::NotAreas);
        };
        if [a, b, c] != NAME {
            return Err(AreasBytesError::NotAreas);
        }
        match version {
            VERSION => read_version_1(bytes),
            _ => Err(AreasBytesError::UnknownVersion(version)),
        }
    }
}

fn read_version_1(bytes: &[u8]) -> Result<UserAreas, AreasBytesError> {
    let wrong_length = AreasBytesError::WrongLength(bytes.len());
    if bytes.len() != AREAS_BYTES {
        return Err(wrong_length);
    }
    let (head, rest) = bytes.split_first_chunk::<4>().ok_or(wrong_length)?;
    let (sum, body) = rest.split_first_chunk().ok_or(wrong_length)?;
    if u32::from_le_bytes(*sum) != check_sum(head, body) {
        return Err(AreasBytesError::WrongCheckSum);
    }

    let (switch, body) = body.split_first_chunk().ok_or(wrong_length)?;
    let (revision, body) = body.split_first_chunk().ok_or(wrong_length)?;
    let (added, body) = body.split_first_chunk().ok_or(wrong_length)?;
    let (locked, body) = body.split_first_chunk().ok_or(wrong_length)?;
    let (by_day, body) = body.split_first_chunk().ok_or(wrong_length)?;
    let (in_infrared, body) = body.split_first_chunk().ok_or(wrong_length)?;
    let (blocks, _) = body.as_chunks();
    let set = |bytes: &[u8; CELL_SET_BYTES]| CellSet::from_bytes(bytes);

    let mut areas = UserAreas {
        filter: match switch {
            [0, 0, 0, 0] => FilterSwitch::On,
            [1, 0, 0, 0] => FilterSwitch::Off,
            _ => return Err(AreasBytesError::ImpossibleValue),
        },
        revision: u64::from_le_bytes(*revision),
        added: set(added),
        locked: set(locked),
        new_by_day: set(by_day),
        new_in_infrared: set(in_infrared),
        ..UserAreas::default()
    };
    let blocks = blocks.iter().map(|block| u32::from_le_bytes(*block));
    let dated = Cell::all().zip(blocks).filter(|(_, value)| *value > 0);
    let (ended, removed): (Vec<_>, Vec<_>) = dated.partition(|(_, value)| value & ENDED != 0);
    let block = |(cell, value): (Cell, u32)| Some((cell, (value & !ENDED).checked_sub(1)?));
    areas.set_removed(removed.into_iter().filter_map(block));
    if ended.iter().any(|(_, value)| *value == ENDED) {
        return Err(AreasBytesError::ImpossibleValue);
    }
    areas.set_ended(ended.into_iter().filter_map(block));
    if has_two_marks([&areas.added, &areas.removed, &areas.locked]) {
        return Err(AreasBytesError::ImpossibleValue);
    }
    Ok(areas)
}
