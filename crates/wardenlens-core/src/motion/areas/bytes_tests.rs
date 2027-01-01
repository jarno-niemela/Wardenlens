//! The stored form: what goes in comes out, and nothing else is accepted.

use proptest::prelude::*;

use super::super::grid::{Cell, CellSet};
use super::super::picture::Mode;
use super::super::scene::block;
use super::*;

/// The check sum of the format, written down once more.
fn seal(bytes: &mut [u8]) {
    let mut sum = 2_166_136_261_u32;
    for (at, byte) in bytes.iter().enumerate() {
        if !(4..8).contains(&at) {
            sum = (sum ^ u32::from(*byte)).wrapping_mul(16_777_619);
        }
    }
    bytes[4..8].copy_from_slice(&sum.to_le_bytes());
}

fn full_areas() -> UserAreas {
    let at = |column, row| CellSet::from_iter(Cell::new(column, row));
    let mut areas = UserAreas {
        filter: FilterSwitch::Off,
        revision: 0x1112_1314_1516_1718,
        added: at(0, 0),
        locked: at(31, 0),
        new_by_day: at(8, 1),
        new_in_infrared: at(16, 23),
        ..UserAreas::default()
    };
    areas.set_removed([(Cell::new(31, 23).unwrap(), 0x0102_0304)].into_iter());
    areas.set_ended([(Cell::new(13, 0).unwrap(), 9)].into_iter());
    areas
}

#[test]
fn the_layout_is_the_documented_one() {
    let mut expected = vec![0; 20 + 5 * 96 + 4 * 768];
    expected[..4].copy_from_slice(b"WMA\x01");
    expected[8] = 1;
    expected[12..20].copy_from_slice(&[0x18, 0x17, 0x16, 0x15, 0x14, 0x13, 0x12, 0x11]);
    expected[20] = 1; // column 0, row 0
    expected[116 + 3] = 0x80; // column 31, row 0
    expected[212 + 4 + 1] = 1; // column 8, row 1
    expected[308 + 92 + 2] = 1; // column 16, row 23
    expected[404 + 1] = 0x20; // column 13, row 0
    expected[500 + 4 * 13..][..4].copy_from_slice(&[0x0a, 0, 0, 0]);
    expected[500 + 4 * 767..].copy_from_slice(&[0x05, 0x03, 0x02, 0x01]);
    seal(&mut expected);
    let areas = full_areas();
    assert_eq!(areas.to_bytes(), expected);
    assert_eq!(UserAreas::from_bytes(&expected), Ok(areas));
    assert_eq!(expected.len(), AREAS_BYTES);
    const { assert!(AREAS_BYTES <= 4 * 1024, "the limit of the store") };
}

/// Version 2 is version 1 and one more set of cells at the end.
#[test]
fn cells_that_are_not_watched_make_it_version_2_and_only_they_do() {
    let mut areas = full_areas();
    let first = areas.to_bytes();
    areas.not_watched = CellSet::from_iter(Cell::new(9, 23));
    let mut expected = first.clone();
    expected[3] = 2;
    expected.resize(3_572 + 96, 0);
    expected[3_572 + 92 + 1] = 2; // column 9, row 23
    seal(&mut expected);
    assert_eq!(areas.to_bytes(), expected);
    assert_eq!(expected.len(), AREAS_BYTES_NOT_WATCHED);
    const {
        assert!(
            AREAS_BYTES_NOT_WATCHED <= 4 * 1024,
            "the limit of the store"
        );
    };
    assert_eq!(UserAreas::from_bytes(&expected), Ok(areas.clone()));
    areas.not_watched = CellSet::EMPTY;
    assert_eq!(
        areas.to_bytes(),
        first,
        "a program from before reads it again"
    );

    for length in (4..expected.len()).step_by(7).chain([3_572, 3_669]) {
        let mut other = expected.clone();
        other.resize(length, 0);
        let wrong = AreasBytesError::WrongLength {
            found: length,
            expected: 3_668,
        };
        assert_eq!(UserAreas::from_bytes(&other), Err(wrong));
    }
    for at in 4..expected.len() {
        let mut damaged = expected.clone();
        damaged[at] ^= 0x10;
        let read = UserAreas::from_bytes(&damaged);
        assert_eq!(read, Err(AreasBytesError::WrongCheckSum), "byte {at}");
    }
}

#[test]
fn impossible_cells_that_are_not_watched_are_refused() {
    let (added, locked, removed, not_watched) = (20, 116, 500, 3_572);
    let with = |changes: &[(usize, u8)]| {
        let mut areas = UserAreas {
            not_watched: block(5, 5, 1, 1),
            ..UserAreas::default()
        };
        let mut bytes = areas.to_bytes();
        areas.not_watched = CellSet::EMPTY;
        bytes[not_watched + 5 * 4] = 0;
        for (at, value) in changes {
            bytes[*at] = *value;
        }
        seal(&mut bytes);
        UserAreas::from_bytes(&bytes)
    };
    let all: Vec<_> = (not_watched..not_watched + 96)
        .map(|at| (at, 255))
        .collect();
    // 76 cells are watched: 9 bytes and 4 bits.
    let mut too_many = all.clone();
    too_many.truncate(96 - 9);
    too_many[0].1 = 0x0f;
    let mut enough = too_many.clone();
    enough[0].1 = 0x07;
    assert_eq!(with(&enough).unwrap().not_watched.len(), 768 - 77);
    let table: [(&str, &[(usize, u8)]); 6] = [
        ("version 2 without a cell", &[]),
        ("and added", &[(not_watched, 1), (added, 1)]),
        ("and locked", &[(not_watched, 1), (locked, 1)]),
        ("and removed", &[(not_watched, 1), (removed, 1)]),
        ("76 cells are watched", &too_many),
        ("none is watched", &all),
    ];
    for (name, changes) in table {
        let refused = Err(AreasBytesError::ImpossibleValue);
        assert_eq!(with(changes), refused, "{name}");
    }
}

#[test]
fn a_removal_in_block_0_is_kept() {
    let mut areas = UserAreas::default();
    areas.set_removed([(Cell::new(3, 3).unwrap(), 0)].into_iter());
    let back = UserAreas::from_bytes(&areas.to_bytes()).unwrap();
    assert_eq!(*back.cells(AreaMark::Removed), block(3, 3, 1, 1));
    assert_eq!(back, areas);
}

#[test]
fn each_kind_of_damage_has_its_error() {
    let good = full_areas().to_bytes();
    let read = |bytes: &[u8]| UserAreas::from_bytes(bytes).unwrap_err();
    for bytes in [&[][..], b"WMA", b"WMM\x01", &[0; AREAS_BYTES], &[0; 5000]] {
        assert_eq!(read(bytes), AreasBytesError::NotAreas);
    }
    for version in [0, 3, 255] {
        let mut other = good.clone();
        other[3] = version;
        // A later version may be longer or shorter.
        for bytes in [&other[..], &other[..50]] {
            assert_eq!(read(bytes), AreasBytesError::UnknownVersion(version));
        }
    }
    let wrong = |found| AreasBytesError::WrongLength {
        found,
        expected: AREAS_BYTES,
    };
    let mut long = good.clone();
    long.push(0);
    assert_eq!(read(&long), wrong(3573));
    long.resize(1 << 20, 0);
    assert_eq!(read(&long), wrong(1 << 20));
    for length in 4..good.len() {
        assert_eq!(read(&good[..length]), wrong(length));
    }
    for at in 4..good.len() {
        let mut damaged = good.clone();
        damaged[at] ^= 0x10;
        assert_eq!(read(&damaged), AreasBytesError::WrongCheckSum, "byte {at}");
    }
}

#[test]
fn values_that_no_areas_have_are_refused() {
    let added = 20;
    let (locked, removed) = (added + 96, added + 5 * 96);
    let table: [(&str, &[usize]); 9] = [
        ("switch", &[8, 8]),
        ("zeros", &[9]),
        ("off and a zero", &[8, 9]),
        ("the last zero", &[11]),
        ("ended without a block", &[404]),
        ("added and locked", &[added, locked]),
        ("added and removed", &[added, removed]),
        ("locked and removed", &[locked, removed]),
        ("all three", &[added, locked, removed]),
    ];
    for (name, places) in table {
        let mut bytes = UserAreas::default().to_bytes();
        for at in places {
            bytes[*at] += 1;
        }
        seal(&mut bytes);
        let read = UserAreas::from_bytes(&bytes);
        assert_eq!(read, Err(AreasBytesError::ImpossibleValue), "{name}");
    }
}

#[test]
fn an_error_names_its_cause() {
    let table = [
        (AreasBytesError::NotAreas, "not stored mask areas"),
        (AreasBytesError::UnknownVersion(9), "unknown version 9"),
        (
            AreasBytesError::WrongLength {
                found: 7,
                expected: 3668,
            },
            "7 bytes instead of 3668",
        ),
        (AreasBytesError::WrongCheckSum, "check sum"),
        (AreasBytesError::ImpossibleValue, "impossible values"),
    ];
    for (error, text) in table {
        assert!(error.to_string().contains(text), "{error}");
    }
}

fn cells() -> impl Strategy<Value = CellSet> {
    any::<[[u8; 32]; 3]>().prop_map(|rows| {
        let mut bytes = [0; 96];
        bytes.copy_from_slice(rows.as_flattened());
        CellSet::from_bytes(&bytes)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn areas_survive_storing(
        marks in proptest::collection::vec(0_u8..5, 768),
        first in 0..u32::MAX - 768,
        (by_day, in_infrared) in (cells(), cells()),
        revision: u64,
        is_off: bool,
    ) {
        let of = |mark| {
            let marked = Cell::all().zip(&marks).filter(move |(_, own)| **own == mark);
            marked.map(|(cell, _)| cell)
        };
        let mut areas = UserAreas {
            filter: if is_off { FilterSwitch::Off } else { FilterSwitch::On },
            revision,
            added: of(1).collect(),
            locked: of(2).collect(),
            not_watched: of(4).collect(),
            new_by_day: by_day,
            new_in_infrared: in_infrared,
            ..UserAreas::default()
        };
        areas.set_removed(of(3).zip(first..));
        prop_assert_eq!(UserAreas::from_bytes(&areas.to_bytes()), Ok(areas));
    }

    /// Bytes that are sealed as if they were good.
    #[test]
    fn whatever_is_accepted_is_stored_as_the_same_bytes(
        changes in proptest::collection::vec((8..AREAS_BYTES, any::<u8>()), 0..4),
    ) {
        let mut bytes = full_areas().to_bytes();
        for (at, value) in changes {
            bytes[at] = value;
        }
        seal(&mut bytes);
        match UserAreas::from_bytes(&bytes) {
            Ok(areas) => prop_assert_eq!(areas.to_bytes(), bytes),
            Err(error) => prop_assert_eq!(error, AreasBytesError::ImpossibleValue),
        }
    }
}

#[test]
fn each_mode_keeps_its_own_new_cells() {
    let mut areas = UserAreas::default();
    let (left, right) = (block(2, 2, 3, 1), block(20, 2, 3, 1));
    areas.add_new(Mode::Day, &left);
    areas.add_new(Mode::Infrared, &right);
    areas.see(Mode::Day, &block(2, 2, 1, 1));
    areas.keep_new(Mode::Infrared, &block(20, 2, 2, 1));
    let back = UserAreas::from_bytes(&areas.to_bytes()).unwrap();
    assert_eq!(back.new_cells(Mode::Day), block(3, 2, 2, 1));
    assert_eq!(back.new_cells(Mode::Infrared), block(20, 2, 2, 1));
}

/// No camera gets to the last block, but its removal must not turn into one that has ended.
#[test]
fn a_removal_and_one_that_has_ended_stay_what_they_are_in_every_block() {
    let [removed, ended] = [3, 4].map(|column| Cell::new(column, 4).unwrap());
    for block in [0, 1 << 31, u32::MAX - 1, u32::MAX] {
        let mut areas = UserAreas::default();
        areas.set_removed([(removed, block)].into_iter());
        areas.set_ended([(ended, block)].into_iter());
        let back = UserAreas::from_bytes(&areas.to_bytes()).unwrap();
        assert_eq!(
            *back.cells(AreaMark::Removed),
            [removed].into_iter().collect()
        );
        assert_eq!(back.ended, [ended].into_iter().collect());
    }
}
