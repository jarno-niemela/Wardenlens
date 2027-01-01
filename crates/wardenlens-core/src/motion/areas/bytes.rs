//! The stored form of the user areas (ADR 0017 section 4, "Storage").
//!
//! | bytes | content |
//! |---|---|
//! | 0..3 | `WMA` |
//! | 3 | version, 1 or 2 |
//! | 4..8 | FNV-1a check sum of all other bytes |
//! | 8 | 1 when the filter is off, else 0 |
//! | 9..12 | zero |
//! | 12..20 | revision |
//! | 20..116 | added cells |
//! | 116..212 | locked cells |
//! | 212..308 | cells that are new by day |
//! | 308..404 | cells that are new in infrared |
//! | 404..500 | cells whose removal has ended since the last edit |
//! | 500..3572 | 4 bytes per cell in reading order: 0, or 1 more than the block in which it was removed |
//! | 3572..3668 | only in version 2: cells that are not watched, at least one |
//!
//! A set of cells has 4 bytes per row, and bit `n` is column `n`. All numbers are little
//! endian. Another version keeps the first 8 bytes; the store takes at most 4 KiB.
//!
//! Version 2 is written only if a cell is not watched. So a program from before it still reads
//! what it can obey. One that meets version 2 reports an unknown version, and then it filters
//! nothing and lets nobody change the areas: they are neither lost nor forgotten in silence.

use thiserror::Error;

use super::super::check_sum::check_sum;
use super::super::grid::{CELL_SET_BYTES, Cell, CellSet};
use super::edit::{has_too_few_watched, has_two_marks};
use super::{FilterSwitch, UserAreas, at};

/// The length of the stored form in bytes, if every cell is watched.
pub const AREAS_BYTES: usize = 3_572;
/// Its length if there are cells that are not watched.
pub const AREAS_BYTES_NOT_WATCHED: usize = 3_668;

/// The blocks of the removals: 4 bytes for each of the 768 cells.
const BLOCKS_BYTES: usize = 3_072;

const NAME: [u8; 3] = *b"WMA";
const ALL_WATCHED: u8 = 1;
const WITH_NOT_WATCHED: u8 = 2;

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
    /// The length is not that of the version, [`AREAS_BYTES`] or [`AREAS_BYTES_NOT_WATCHED`].
    #[error("stored mask areas have {found} bytes instead of {expected}")]
    WrongLength {
        /// The length of the bytes.
        found: usize,
        /// That of the version they name.
        expected: usize,
    },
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
        let mut body = Vec::with_capacity(AREAS_BYTES_NOT_WATCHED);
        body.extend([u8::from(self.filter == FilterSwitch::Off), 0, 0, 0]);
        body.extend(self.revision.to_le_bytes());
        for cells in [
            &self.added,
            &self.locked,
            &self.new_by_day,
            &self.new_in_infrared,
            &self.ended,
        ] {
            body.extend(cells.to_bytes());
        }
        for cell in Cell::all() {
            let is_dated = self.removed.contains(cell) || self.ended.contains(cell);
            let block = at(&self.removed_in, cell).saturating_add(u32::from(is_dated));
            body.extend(block.to_le_bytes());
        }
        let version = if self.not_watched.is_empty() {
            ALL_WATCHED
        } else {
            body.extend(self.not_watched.to_bytes());
            WITH_NOT_WATCHED
        };
        let [a, b, c] = NAME;
        let head = [a, b, c, version];
        let mut bytes = Vec::with_capacity(AREAS_BYTES_NOT_WATCHED);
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
            ALL_WATCHED => read(bytes, AREAS_BYTES),
            WITH_NOT_WATCHED => read(bytes, AREAS_BYTES_NOT_WATCHED),
            _ => Err(AreasBytesError::UnknownVersion(version)),
        }
    }
}

/// Reads either version, of `expected` bytes. What follows the blocks in the longer one are the
/// cells that are not watched.
fn read(bytes: &[u8], expected: usize) -> Result<UserAreas, AreasBytesError> {
    let wrong_length = AreasBytesError::WrongLength {
        found: bytes.len(),
        expected,
    };
    if bytes.len() != expected {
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
    let (ended, body) = body.split_first_chunk().ok_or(wrong_length)?;
    let (blocks, body) = body
        .split_first_chunk::<BLOCKS_BYTES>()
        .ok_or(wrong_length)?;
    let (blocks, _) = blocks.as_chunks();
    let not_watched = body.first_chunk();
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
        not_watched: not_watched.map_or(CellSet::EMPTY, set),
        new_by_day: set(by_day),
        new_in_infrared: set(in_infrared),
        ..UserAreas::default()
    };
    let blocks = blocks.iter().map(|block| u32::from_le_bytes(*block));
    let dated = Cell::all().zip(blocks);
    let dated = dated.filter_map(|(cell, block)| Some((cell, block.checked_sub(1)?)));
    let all_ended = set(ended);
    let (ended, removed): (Vec<_>, Vec<_>) = dated.partition(|(cell, _)| all_ended.contains(*cell));
    areas.set_removed(removed.into_iter());
    areas.set_ended(ended.into_iter());
    if areas.ended != all_ended {
        return Err(AreasBytesError::ImpossibleValue); // one without a block
    }
    let is_wrong_version = not_watched.is_some() == areas.not_watched.is_empty();
    if is_wrong_version
        || has_too_few_watched(&areas.not_watched)
        || has_two_marks([
            &areas.added,
            &areas.removed,
            &areas.locked,
            &areas.not_watched,
        ])
    {
        return Err(AreasBytesError::ImpossibleValue);
    }
    Ok(areas)
}
