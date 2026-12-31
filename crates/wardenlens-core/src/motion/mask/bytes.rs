//! The stored form of the learned mask (ADR 0017 section 4, "Storage").
//!
//! | bytes | content |
//! |---|---|
//! | 0..3 | `WMM` |
//! | 3 | version, 2 |
//! | 4..8 | blocks since the start |
//! | 8, 9 | hour of the block, slot of the hour |
//! | 10..12 | zero |
//! | 12..16 | FNV-1a check sum of all other bytes |
//! | 16.. | 26 bytes per cell in reading order, by day and then in infrared |
//!
//! A cell: 42 hour counts of 4 bits, the newest first and in the low half of
//! its byte; the usual size in 1/256 cells (2 bytes); the blocks since the last
//! hour with motion; the slots of the running hour in bits 0 to 3, and bit 7 when
//! the cell is learned; the blocks since the size was last renewed in bits 0 to 6.
//! The largest smaller hit since then has 4 bits: the lower 3 are bits 4 to 6 of the
//! byte before, the highest is bit 7 of this one. All numbers are little endian.
//!
//! Version 1 had the first 25 bytes of each cell, without smaller hits. It is still read.
//! The size was then renewed by the last hit those bytes prove: in the running hour, or in
//! the last hour with motion. A size in an added area that rests on less is long ago.

use thiserror::Error;

use super::super::check_sum::check_sum;
use super::super::constants::{COLUMNS, ROWS};
use super::super::grid::{Cell, CellSet};
use super::constants::{
    BLOCK_HOURS, FORGET_BLOCKS, HOUR_SLOTS, KEPT_BLOCKS, LARGEST_USUAL_BLOB, MOTION_SLOTS,
};
use super::history::{CellHistory, History, ModeHistory, SIZE_PARTS};

/// The length of the stored form in bytes.
pub const MASK_BYTES: usize = 39_952;

const NAME: [u8; 3] = *b"WMM";
const VERSION: u8 = 2;
const HEADER_BYTES: usize = 16;
const CELL_BYTES: usize = 26;
const CELL_BYTES_1: usize = 25;
/// The cells of both modes.
const CELLS: usize = 2 * COLUMNS * ROWS;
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
    /// The length is not that of its version, [`MASK_BYTES`] for the present one.
    #[error("stored motion mask has {0} bytes, which is not the length of its version")]
    WrongLength(usize),
    /// The check sum does not match.
    #[error("stored motion mask is damaged: wrong check sum")]
    WrongCheckSum,
    /// The check sum matches, but no mask can have these values.
    #[error("stored motion mask has impossible values")]
    ImpossibleValue,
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
            let (low, high) = (history.smaller & 0x07, history.smaller >> 3);
            cells.push(history.slots | (low << 4) | learned);
            cells.push(history.since_hit | (high << 7));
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
    match version {
        1 => read::<CELL_BYTES_1>(bytes),
        VERSION => read::<CELL_BYTES>(bytes),
        _ => Err(MaskBytesError::UnknownVersion(version)),
    }
}

/// Reads a version with `N` bytes per cell. All have the same header.
fn read<const N: usize>(bytes: &[u8]) -> Result<History, MaskBytesError> {
    let wrong_length = MaskBytesError::WrongLength(bytes.len());
    if bytes.len() != CELLS.saturating_mul(N).saturating_add(HEADER_BYTES) {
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
    let (cells, _) = cells.as_chunks::<N>();
    let (day, infrared) = cells.split_at(cells.len() / 2);
    Ok(History {
        day: read_mode(day, hour, slot)?,
        infrared: read_mode(infrared, hour, slot)?,
        block: u32::from_le_bytes([b0, b1, b2, b3]),
        hour,
        slot,
    })
}

fn read_mode<const N: usize>(
    cells: &[[u8; N]],
    hour: u8,
    slot: u8,
) -> Result<ModeHistory, MaskBytesError> {
    let mut mode = ModeHistory::new();
    let mut learned = CellSet::EMPTY;
    for ((history, bytes), cell) in mode.cells.iter_mut().zip(cells).zip(Cell::all()) {
        let Some((known, rest)) = bytes.split_first_chunk::<CELL_BYTES_1>() else {
            return Err(MaskBytesError::ImpossibleValue);
        };
        let [hours @ .., size0, size1, idle, last] = *known;
        let (pairs, _) = history.hours.as_chunks_mut::<2>();
        for ([newer, older], byte) in pairs.iter_mut().zip(hours) {
            (*newer, *older) = (byte & 0x0f, byte >> 4);
        }
        history.size = u16::from_le_bytes([size0, size1]);
        history.idle = idle;
        if let [age, ..] = *rest {
            history.slots = last & 0x0f;
            history.since_hit = age & 0x7f;
            history.smaller = ((last >> 4) & 0x07) | ((age >> 7) << 3);
        } else {
            history.slots = last & !LEARNED;
            history.since_hit = if history.slots > 0 { 0 } else { idle };
        }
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
        && history.smaller <= CellHistory::LARGEST_SMALLER
        // Without a smaller hit, the last one renewed the size, or the smaller ones ended.
        && (history.smaller > 0
            || history.since_hit <= history.idle
            || history.since_hit == CellHistory::LONG_AGO)
        && (history.smaller > 0 || history.slots == 0 || history.since_hit == 0)
        && history.slots <= slot
        && whole_hours <= hour
        && (history.slots < MOTION_SLOTS || running > 0)
        && newest.map_or(idle >= KEPT_BLOCKS, |newest| newest == idle)
        && (!is_learned || history.idle <= FORGET_BLOCKS)
}
