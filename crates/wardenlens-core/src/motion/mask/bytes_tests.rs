//! The stored form: what goes in comes out, and nothing else is accepted.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use proptest::prelude::*;

use super::super::grid::{Cell, CellSet};
use super::super::picture::Mode;
use super::super::scene::Dice;
use super::bytes::{MASK_BYTES, MaskBytesError};
use super::history::{CellHistory, History};
use super::scenes::{all_hit, random};
use super::{MotionMask, bytes};

/// Some days in which every cell moves now and then, in both modes.
fn lived(seed: u32, slots: u32) -> History {
    let mut dice = Dice::new(seed);
    let mut history = History::new();
    let mut hits = all_hit(0);
    for slot in 0..slots {
        if slot % 12 == 0 {
            for peak in hits.as_flattened_mut() {
                let is_moving = random(&mut dice) < 0.4;
                *peak = if is_moving {
                    u8::try_from(dice.roll(25)).unwrap()
                } else {
                    0
                };
            }
        }
        let mode = if dice.roll(4) == 0 {
            Mode::Infrared
        } else {
            Mode::Day
        };
        if dice.roll(3) > 0 {
            history.train(mode, &hits);
        }
        history.next_slot(&CellSet::EMPTY);
    }
    history
}

/// The check sum of the format, written down once more.
fn seal(bytes: &mut [u8]) {
    let mut sum = 2_166_136_261_u32;
    for (at, byte) in bytes.iter().enumerate() {
        if !(12..16).contains(&at) {
            sum = (sum ^ u32::from(*byte)).wrapping_mul(16_777_619);
        }
    }
    bytes[12..16].copy_from_slice(&sum.to_le_bytes());
}

fn read(bytes: &[u8]) -> Result<History, MaskBytesError> {
    MotionMask::from_bytes(bytes).map(|mask| mask.history)
}

#[test]
fn the_layout_is_the_documented_one() {
    let mut history = History::new();
    (history.block, history.hour, history.slot) = (0x0102_0304, 7, 11);
    let mut hours = [0; 42];
    (hours[1], hours[2], hours[41]) = (8, 1, 6);
    // The last cell of the picture, in infrared.
    history.infrared.cells[767] = CellHistory {
        hours,
        size: 0x0403,
        idle: 1,
        slots: 2,
        since_hit: 5,
        smaller: 11,
    };
    history.infrared.learned = Cell::new(31, 23).into_iter().collect();
    let stored = bytes::to_bytes(&history);

    assert_eq!(stored.len(), MASK_BYTES);
    assert_eq!(MASK_BYTES, 16 + 2 * 768 * 26);
    assert_eq!(stored[..12], *b"WMM\x02\x04\x03\x02\x01\x07\x0b\0\0");
    let mut empty = [0; 26];
    (empty[23], empty[25]) = (91, 91);
    assert_eq!(stored[16..42], empty);
    let mut cell = [0; 26];
    (cell[0], cell[1], cell[20]) = (0x80, 0x01, 0x60);
    (cell[21], cell[22], cell[23], cell[24]) = (0x03, 0x04, 1, 0xb2);
    cell[25] = 0x85;
    assert_eq!(stored[MASK_BYTES - 26..], cell);
    let mut sealed = stored.clone();
    seal(&mut sealed);
    assert_eq!(sealed, stored);
    assert_eq!(read(&stored), Ok(history));
}

#[test]
fn a_long_life_survives_storing() {
    let history = lived(7, 5 * 288);
    assert!(history.day.learned.len() > 300);
    assert_eq!(read(&bytes::to_bytes(&history)), Ok(history));
}

/// The same life as version 1 stored it: 25 bytes per cell, without the last hit.
fn version_1(history: &History) -> Vec<u8> {
    let stored = bytes::to_bytes(history);
    let mut old = stored[..16].to_vec();
    old[3] = 1;
    for cell in stored[16..].chunks(26) {
        old.extend(&cell[..24]);
        old.push(cell[24] & 0x8f);
    }
    seal(&mut old);
    old
}

#[test]
fn version_1_is_read_with_the_last_hit_that_it_proves() {
    let mut history = lived(7, 5 * 288 + 5);
    let old = version_1(&history);
    assert_eq!(old.len(), 38_416);
    let read_back = read(&old).unwrap();
    let mut kinds = [0; 3];
    for cell in history
        .day
        .cells
        .iter_mut()
        .chain(&mut history.infrared.cells)
    {
        let proven = if cell.slots > 0 { 0 } else { cell.idle };
        cell.smaller = 0;
        kinds[usize::from(cell.slots > 0)] += 1;
        kinds[2] += u32::from(cell.since_hit < proven);
        cell.since_hit = proven;
    }
    assert!(kinds.iter().all(|count| *count > 10), "{kinds:?}");
    assert_eq!(read_back, history);
    assert_eq!(read(&bytes::to_bytes(&history)), Ok(history));

    // Hit in 2 slots of the running hour, which is no hour with motion yet.
    let history = read(&one_cell()).unwrap();
    assert_eq!(history.day.cells[0].idle, 3);
    assert_eq!(read(&version_1(&history)), Ok(history));

    for length in [4, 38_415, 38_417, MASK_BYTES] {
        let mut other = old.clone();
        other.resize(length, 0);
        assert_eq!(read(&other), Err(MaskBytesError::WrongLength(length)));
    }
    // It had nothing in the bits of the smaller hits.
    let mut flag = old.clone();
    flag[16 + 24] |= 0x10;
    seal(&mut flag);
    assert_eq!(read(&flag), Err(MaskBytesError::ImpossibleValue));
    let mut damaged = old;
    damaged[38_415] ^= 1;
    assert_eq!(read(&damaged), Err(MaskBytesError::WrongCheckSum));
}

#[test]
fn each_kind_of_damage_has_its_error() {
    let good = MotionMask::new().to_bytes();
    let with = |at: usize, value: u8| {
        let mut bytes = good.clone();
        bytes[at] = value;
        bytes
    };
    assert_eq!(read(&[]), Err(MaskBytesError::NotAMask));
    assert_eq!(read(b"WMM"), Err(MaskBytesError::NotAMask));
    for at in 0..3 {
        assert_eq!(read(&with(at, b'X')), Err(MaskBytesError::NotAMask));
    }
    for version in [0, 3, 255] {
        assert_eq!(
            read(&with(3, version)),
            Err(MaskBytesError::UnknownVersion(version))
        );
        // Another version may have another length.
        assert_eq!(
            read(&with(3, version)[..4]),
            Err(MaskBytesError::UnknownVersion(version))
        );
    }
    for length in [4, 15, 16, MASK_BYTES - 1] {
        assert_eq!(
            read(&good[..length]),
            Err(MaskBytesError::WrongLength(length))
        );
    }
    for more in [1, 26, 10_000_000] {
        let mut long = good.clone();
        long.resize(MASK_BYTES + more, 0);
        assert_eq!(
            read(&long),
            Err(MaskBytesError::WrongLength(MASK_BYTES + more))
        );
    }
    for at in [4, 9, 10, 12, 15, 16, MASK_BYTES - 1] {
        assert_eq!(
            read(&with(at, good[at] ^ 1)),
            Err(MaskBytesError::WrongCheckSum)
        );
    }
}

/// Which byte gets which value.
type Changes = &'static [(usize, u8)];

/// A mask whose first cell by day was hit in 2 slots of this hour and has 8 hours 3 blocks ago.
fn one_cell() -> Vec<u8> {
    let mut history = History::new();
    history.slot = 5;
    let mut hours = [0; 42];
    hours[3] = 8;
    history.day.cells[0] = CellHistory {
        hours,
        size: 24 * 256,
        idle: 3,
        slots: 2,
        since_hit: 0,
        smaller: 0,
    };
    bytes::to_bytes(&history)
}

/// Makes the changes in that cell and in the same one in infrared.
fn check(cases: &[(&str, Changes, bool)]) {
    let base = one_cell();
    assert!(read(&base).is_ok());
    for &(name, changes, is_good) in cases {
        let mut bytes = base.clone();
        for &(at, value) in changes {
            bytes[at] = value;
        }
        seal(&mut bytes);
        let expected = if is_good {
            Ok(())
        } else {
            Err(MaskBytesError::ImpossibleValue)
        };
        assert_eq!(read(&bytes).map(|_| ()), expected, "{name}");
        // The same cell in infrared.
        let mut other = bytes.clone();
        other[16..42].copy_from_slice(&base[16 + 768 * 26..42 + 768 * 26]);
        other[16 + 768 * 26..42 + 768 * 26].copy_from_slice(&bytes[16..42]);
        seal(&mut other);
        assert_eq!(read(&other).map(|_| ()), expected, "{name}, infrared");
    }
}

/// Bytes with a good check sum can still hold values that no mask reaches.
#[test]
fn impossible_values_are_refused_at_their_limits() {
    let cases: [(&str, Changes, bool); 21] = [
        (
            "8 hours in hour 7, its third slot hit",
            &[(8, 7), (16, 8), (39, 0), (40, 5)],
            true,
        ),
        ("9 of them", &[(8, 7), (16, 9), (39, 0), (40, 5)], false),
        (
            "8 hours in hour 7, 2 slots hit",
            &[(8, 7), (16, 8), (39, 0), (40, 2)],
            false,
        ),
        ("2 hours in hour 0", &[(16, 2), (39, 0), (40, 5)], false),
        ("3 slots hit, but no hour counted", &[(40, 3)], false),
        ("hour 7", &[(8, 7)], true),
        ("hour 8", &[(8, 8)], false),
        ("slot 11", &[(9, 11)], true),
        ("slot 12", &[(9, 12)], false),
        ("fewer slots than hits", &[(9, 1)], false),
        ("first spare byte", &[(10, 1)], false),
        ("second spare byte", &[(11, 1)], false),
        ("9 hours in a block", &[(17, 0x90)], false),
        ("size over 24 cells", &[(37, 1)], false),
        ("idle later than the last motion", &[(39, 4)], false),
        ("idle earlier than the last motion", &[(39, 2)], false),
        ("never, but idle for 41 blocks", &[(17, 0), (39, 41)], false),
        ("motion before the counts", &[(17, 0), (39, 42)], true),
        (
            "learned, idle for 90 blocks",
            &[(17, 0), (39, 90), (40, 0x80)],
            true,
        ),
        (
            "learned, idle for 91 blocks",
            &[(17, 0), (39, 91), (40, 0x80)],
            false,
        ),
        ("idle for 92 blocks", &[(17, 0), (39, 92)], false),
    ];
    check(&cases);
}

#[test]
fn an_impossible_last_hit_is_refused() {
    check(&[
        ("hit this hour and not", &[(41, 1)], false),
        ("hit 3 blocks ago", &[(40, 0), (41, 3)], true),
        (
            "last hit before its hour with motion",
            &[(40, 0), (41, 4)],
            false,
        ),
        (
            "hit 91 blocks ago",
            &[(17, 0), (39, 91), (40, 0), (41, 91)],
            true,
        ),
        (
            "hit 92 blocks ago",
            &[(17, 0), (39, 91), (40, 0), (41, 92)],
            false,
        ),
        // Smaller hits: 1 has bit 4 of byte 40, and 8 bit 7 of byte 41.
        ("a smaller hit this hour", &[(40, 0x12), (41, 1)], true),
        ("one after 3 blocks", &[(40, 0x10), (41, 4)], true),
        ("91 blocks before it", &[(40, 0x10), (41, 91)], true),
        ("127 blocks before it", &[(40, 0x10), (41, 127)], true),
        ("91 blocks, and it ended", &[(40, 0), (41, 91)], true),
        ("90 blocks, and it ended", &[(40, 0), (41, 90)], false),
        ("92 blocks, and it ended", &[(40, 0), (41, 92)], false),
        ("91 blocks, it ended, a hit", &[(41, 91)], false),
        ("one of 11 cells", &[(40, 0x32), (41, 0x80)], true),
        ("one of 12 cells", &[(40, 0x42), (41, 0x80)], false),
    ]);
}

#[test]
fn errors_name_what_was_found() {
    for (error, text) in [
        (MaskBytesError::NotAMask, "not a stored motion mask"),
        (
            MaskBytesError::UnknownVersion(9),
            "stored motion mask has unknown version 9",
        ),
        (
            MaskBytesError::WrongLength(7),
            "stored motion mask has 7 bytes, which is not the length of its version",
        ),
        (
            MaskBytesError::WrongCheckSum,
            "stored motion mask is damaged: wrong check sum",
        ),
        (
            MaskBytesError::ImpossibleValue,
            "stored motion mask has impossible values",
        ),
    ] {
        assert_eq!(error.to_string(), text);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn any_life_survives_storing(seed in any::<u32>(), slots in 0_u32..400) {
        let history = lived(seed, slots);
        prop_assert_eq!(read(&bytes::to_bytes(&history)), Ok(history));
    }

    #[test]
    fn any_changed_byte_is_an_error(seed in any::<u32>(), at in 0..MASK_BYTES, change in 1_u8..) {
        let mut stored = bytes::to_bytes(&lived(seed, 30));
        stored[at] ^= change;
        prop_assert!(read(&stored).is_err());
    }

    #[test]
    fn any_prefix_or_other_bytes_are_an_error(
        length in 0..MASK_BYTES,
        other in proptest::collection::vec(any::<u8>(), 0..200),
    ) {
        let stored = MotionMask::new().to_bytes();
        prop_assert!(read(&stored[..length]).is_err());
        prop_assert!(read(&other).is_err());
        prop_assert!(read(&[&stored[..4], &other].concat()).is_err());
    }

    /// Hostile bytes with a good check sum: either refused, or a mask that is
    /// stored as the same bytes and can go on.
    #[test]
    fn forged_cells_are_refused_or_harmless(
        cells in proptest::collection::vec((0..1536_usize, 0..26_usize, any::<u8>()), 1..4),
        hour in 0_u8..8,
        slot in 0_u8..12,
        block in any::<u32>(),
    ) {
        let mut stored = bytes::to_bytes(&lived(1, 60));
        stored[4..8].copy_from_slice(&block.to_le_bytes());
        (stored[8], stored[9]) = (hour, slot);
        for (cell, at, value) in cells {
            stored[16 + cell * 26 + at] = value;
        }
        seal(&mut stored);
        match read(&stored) {
            Err(error) => prop_assert_eq!(error, MaskBytesError::ImpossibleValue),
            Ok(mut history) => {
                prop_assert_eq!(bytes::to_bytes(&history), stored);
                for _ in 0..100 {
                    history.train(Mode::Day, &all_hit(24));
                    history.next_slot(&CellSet::EMPTY);
                }
                prop_assert_eq!(read(&bytes::to_bytes(&history)), Ok(history));
            }
        }
    }
}
