//! The stored form of the learned mask (ADR 0017 section 4, "Storage").
//!
//! | bytes | content |
//! |---|---|
//! | 0..3 | `WMM` |
//! | 3 | version, 1 |
//! | 4..8 | blocks since the start |
//! | 8, 9 | hour of the block, slot of the hour |
//! | 10..12 | zero |
//! | 12..16 | FNV-1a check sum of all other bytes |
//! | 16.. | 25 bytes per cell in reading order, by day and then in infrared |
//!
//! A cell: 42 hour counts of 4 bits, the newest first and in the low half of
//! its byte; the usual size in 1/256 cells (2 bytes); the blocks since the last
//! motion; the slots of the running hour in the low 4 bits, and bit 7 when the
//! cell is learned. All numbers are little endian.

use thiserror::Error;

use super::super::grid::{Cell, CellSet};
use super::constants::{
    BLOCK_HOURS, FORGET_BLOCKS, HOUR_SLOTS, KEPT_BLOCKS, LARGEST_USUAL_BLOB, MOTION_SLOTS,
};
use super::history::{CellHistory, History, ModeHistory, SIZE_PARTS};

/// The length of the stored form in bytes.
pub const MASK_BYTES: usize = 38_416;

const NAME: [u8; 3] = *b"WMM";
const VERSION: u8 = 1;
const HEADER_BYTES: usize = 16;
const CELL_BYTES: usize = 25;
const LEARNED: u8 = 0x80;

/// Why bytes are not a stored mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum MaskBytesError {
    /// The bytes do not begin like a stored mask.
    #[error("not a stored motion mask")]
    NotAMask,
    /// The mask was stored by another version of the program.
    #[error("stored motion mask has unknown version {0}")]
    UnknownVersion(u8),
    /// The length is not [`MASK_BYTES`].
    #[error("stored motion mask has {0} bytes instead of {MASK_BYTES}")]
    WrongLength(usize),
    /// The check sum does not match.
    #[error("stored motion mask is damaged: wrong check sum")]
    WrongCheckSum,
    /// The check sum matches, but no mask can have these values.
    #[error("stored motion mask has impossible values")]
    ImpossibleValue,
}

/// Damage is found with this; it is no protection against forged bytes, whose
/// values are therefore checked too.
fn check_sum(before: &[u8], after: &[u8]) -> u32 {
    before.iter().chain(after).fold(0x811c_9dc5, |sum, &byte| {
        (sum ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

pub(super) fn to_bytes(history: &History) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(MASK_BYTES);
    bytes.extend(NAME);
    bytes.push(VERSION);
    bytes.extend(history.block.to_le_bytes());
    bytes.extend([history.hour, history.slot, 0, 0]);
    let mut cells = Vec::with_capacity(MASK_BYTES.saturating_sub(HEADER_BYTES));
    for mode in [&history.day, &history.infrared] {
        for (cell, history) in Cell::all().zip(&mode.cells) {
            let (pairs, _) = history.hours.as_chunks::<2>();
            cells.extend(pairs.iter().map(|[newer, older]| newer | (older << 4)));
            cells.extend(history.size.to_le_bytes());
            cells.push(history.idle);
            let learned = if mode.learned.contains(cell) {
                LEARNED
            } else {
                0
            };
            cells.push(history.slots | learned);
        }
    }
    bytes.extend(check_sum(&bytes, &cells).to_le_bytes());
    bytes.extend(cells);
    bytes
}

pub(super) fn from_bytes(bytes: &[u8]) -> Result<History, MaskBytesError> {
    let Some((&[a, b, c, version], _)) = bytes.split_first_chunk() else {
        return Err(MaskBytesError::NotAMask);
    };
    if [a, b, c] != NAME {
        return Err(MaskBytesError::NotAMask);
    }
    if version != VERSION {
        return Err(MaskBytesError::UnknownVersion(version));
    }
    let wrong_length = MaskBytesError::WrongLength(bytes.len());
    if bytes.len() != MASK_BYTES {
        return Err(wrong_length);
    }
    let (head, rest) = bytes.split_first_chunk::<12>().ok_or(wrong_length)?;
    let (sum, cells) = rest.split_first_chunk().ok_or(wrong_length)?;
    if u32::from_le_bytes(*sum) != check_sum(head, cells) {
        return Err(MaskBytesError::WrongCheckSum);
    }

    let [_, _, _, _, b0, b1, b2, b3, hour, slot, zeros @ ..] = *head;
    if hour >= BLOCK_HOURS || slot >= HOUR_SLOTS || zeros != [0; 2] {
        return Err(MaskBytesError::ImpossibleValue);
    }
    let (cells, _) = cells.as_chunks();
    let (day, infrared) = cells.split_at(cells.len() / 2);
    Ok(History {
        day: read_mode(day, hour, slot)?,
        infrared: read_mode(infrared, hour, slot)?,
        block: u32::from_le_bytes([b0, b1, b2, b3]),
        hour,
        slot,
    })
}

fn read_mode(
    cells: &[[u8; CELL_BYTES]],
    hour: u8,
    slot: u8,
) -> Result<ModeHistory, MaskBytesError> {
    let mut mode = ModeHistory::new();
    let mut learned = CellSet::EMPTY;
    for ((history, bytes), cell) in mode.cells.iter_mut().zip(cells).zip(Cell::all()) {
        let [hours @ .., size0, size1, idle, last] = *bytes;
        let (pairs, _) = history.hours.as_chunks_mut::<2>();
        for ([newer, older], byte) in pairs.iter_mut().zip(hours) {
            (*newer, *older) = (byte & 0x0f, byte >> 4);
        }
        history.size = u16::from_le_bytes([size0, size1]);
        history.idle = idle;
        history.slots = last & !LEARNED;
        let is_learned = last & LEARNED != 0;
        if !is_possible(history, is_learned, hour, slot) {
            return Err(MaskBytesError::ImpossibleValue);
        }
        if is_learned {
            learned.add(&CellSet::from_iter([cell]));
        }
    }
    mode.learned = learned;
    Ok(mode)
}

/// Whether a cell can have this history `hour` whole hours and `slot` slots
/// into a block. Then it can also go on without leaving its limits.
fn is_possible(history: &CellHistory, is_learned: bool, hour: u8, slot: u8) -> bool {
    let [running, ..] = history.hours;
    let whole_hours = running.saturating_sub(u8::from(history.slots >= MOTION_SLOTS));
    let newest = history.hours.iter().position(|&hours| hours > 0);
    let idle = usize::from(history.idle);
    history.hours.iter().all(|&hours| hours <= BLOCK_HOURS)
        && history.size <= u16::from(LARGEST_USUAL_BLOB).saturating_mul(SIZE_PARTS)
        && history.idle <= CellHistory::LONG_AGO
        && history.slots <= slot
        && whole_hours <= hour
        && (history.slots < MOTION_SLOTS || running > 0)
        && newest.map_or(idle >= KEPT_BLOCKS, |newest| newest == idle)
        && (!is_learned || history.idle <= FORGET_BLOCKS)
}
