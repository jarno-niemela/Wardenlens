//! Adversarial tests for removals that end while a page is open, and for the stored areas (#831),
//! only through the public API.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use wardenlens_core::motion::{
    AREAS_BYTES, AreaMark, AreasEdit, FilterSwitch, MotionMask, UserAreas,
};

/// FNV-1a over everything but the place of the sum.
fn seal(bytes: &mut [u8], sum_at: usize) {
    let mut sum = 0x811c_9dc5_u32;
    for (at, byte) in bytes.iter().enumerate() {
        if !(sum_at..sum_at + 4).contains(&at) {
            sum = (sum ^ u32::from(*byte)).wrapping_mul(0x0100_0193);
        }
    }
    bytes[sum_at..sum_at + 4].copy_from_slice(&sum.to_le_bytes());
}

/// The service in block `block`, after a start with these stored areas.
fn started(block: u32, areas: &UserAreas) -> MotionMask {
    let mut bytes = MotionMask::new().to_bytes();
    bytes[4..8].copy_from_slice(&block.to_le_bytes());
    seal(&mut bytes, 12);
    let mut mask = MotionMask::from_bytes(&bytes).unwrap();
    assert_eq!(mask.progress().blocks, block);
    let stored = UserAreas::from_bytes(&areas.to_bytes()).unwrap();
    assert_eq!(&stored, areas);
    let _ = mask.restore_areas(stored);
    mask
}

type Places = BTreeSet<(u32, u32)>;

fn removed(mask: &MotionMask) -> Places {
    let cells = mask.areas().cells(AreaMark::Removed).iter();
    cells.map(|c| (c.column().into(), c.row().into())).collect()
}

fn edit(cells: &Places, read_in: u32) -> AreasEdit {
    let marks = cells.iter().map(|(c, r)| (AreaMark::Removed, *c, *r));
    AreasEdit::new(marks, FilterSwitch::On)
        .unwrap()
        .read_in(read_in)
}

#[derive(Clone, Copy, Debug)]
enum Op {
    /// Page `.0` reads.
    Read(usize),
    /// Page `.0` turns the mark of these cells over and saves.
    Save(usize, u8),
    Wait(u32),
}

/// What a page has: revision, block, the cells it shows.
type Page = (u64, u32, Places);

/// A cell of the four that are played with.
fn place(n: u32) -> (u32, u32) {
    [(0, 0), (1, 0), (31, 23), (12, 9)][usize::try_from(n).unwrap()]
}

/// The model knows only when the user made each removal: it ends 42 blocks later, and only a user
/// who marks a cell that his page shows without a mark makes a new one.
fn play(ops: &[Op]) -> usize {
    let (mut mask, mut now) = (started(0, &UserAreas::default()), 0);
    let mut made: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut pages: [Page; 2] = [(0, 0, Places::new()), (0, 0, Places::new())];
    let mut dropped = 0;
    for op in ops {
        match *op {
            Op::Read(page) => {
                pages[page] = (mask.areas().revision(), now, removed(&mask));
            }
            Op::Wait(blocks) => {
                now += blocks;
                mask = started(now, mask.areas());
                made.retain(|_, since| now - *since < 42);
            }
            Op::Save(page, turned) => {
                let (revision, read_in, shown) = pages[page].clone();
                if revision != mask.areas().revision() {
                    continue; // 409
                }
                let mut wanted = shown.clone();
                for n in (0..4).filter(|n| turned & (1 << n) != 0) {
                    if !wanted.remove(&place(n)) {
                        wanted.insert(place(n));
                    }
                }
                let edit = edit(&wanted, read_in);
                let to_store = mask.edited_areas(&edit);
                mask.edit_areas(&edit);
                assert_eq!(&to_store, mask.areas(), "what is stored first");
                dropped += shown
                    .intersection(&wanted)
                    .filter(|c| !made.contains_key(c))
                    .count();
                made.retain(|cell, _| wanted.contains(cell));
                for cell in wanted.difference(&shown) {
                    made.insert(*cell, now);
                }
            }
        }
        let expected: Places = made.keys().copied().collect();
        assert_eq!(removed(&mask), expected, "{op:?} in block {now}");
        assert!(!started(now, mask.areas()).restore_areas(mask.areas().clone()));
    }
    dropped
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_removal_lasts_42_blocks_from_the_click_whatever_the_pages_do(
        ops in prop::collection::vec(prop_oneof![
            2 => (0usize..2).prop_map(Op::Read),
            3 => (0usize..2, 0u8..16).prop_map(|(p, t)| Op::Save(p, t)),
            3 => prop_oneof![0u32..4, 38u32..46].prop_map(Op::Wait),
        ], 1..40)
    ) {
        play(&ops);
    }
}

#[test]
fn the_model_meets_removals_that_ended_under_an_open_page() {
    let ops = [Op::Save(0, 1), Op::Read(0), Op::Wait(42), Op::Save(0, 2)];
    assert_eq!(play(&ops), 1);
}

/// The areas are stored before the learned value. If the service dies in between, or the learned value
/// cannot be stored, the next start is one block back; the page is still open, with a valid revision.
#[test]
fn an_ended_removal_is_not_renewed_when_the_learned_value_is_one_save_older() {
    let place = Places::from([(4, 4)]);
    let mut mask = started(10, &UserAreas::default());
    mask.edit_areas(&edit(&place, 10));
    let ended = started(52, mask.areas()).areas().clone();
    let mut mask = started(51, &ended);
    assert_eq!(removed(&mask), Places::new(), "it has ended for the user");
    assert_eq!(mask.areas().revision(), 1, "so the page is valid");
    mask.edit_areas(&edit(&place, 20));
    let later = started(53, mask.areas());
    assert_eq!(removed(&later), Places::new(), "not 42 blocks more");
}

/// Every single byte of a value with all kinds of content: damaged is an error, never fewer marks. Sealed
/// again, it is an error or a value that stays as it is.
#[test]
fn no_damaged_byte_and_no_length_is_read_as_areas() {
    let marks = (0..96).map(|n| {
        let kinds = [AreaMark::Added, AreaMark::Locked, AreaMark::Removed];
        (kinds[usize::try_from(n % 3).unwrap()], n % 32, n / 32 * 7)
    });
    let mut mask = started(5, &UserAreas::default());
    mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::Off).unwrap());
    // Half of the removals have ended, and the rest goes on.
    let good = started(47, mask.areas()).areas().to_bytes();
    assert_eq!(good.len(), AREAS_BYTES);
    assert!(good[404..500].iter().any(|b| *b != 0));
    for at in 0..good.len() {
        assert!(UserAreas::from_bytes(&good[..at]).is_err(), "{at} bytes");
        // The head and every set of cells byte by byte, and some of the blocks.
        if at < 520 || at % 97 == 0 {
            let mut bytes = good.clone();
            bytes[at] ^= [0x01, 0x80, 0xFF][at % 3];
            assert!(UserAreas::from_bytes(&bytes).is_err(), "byte {at}");
            seal(&mut bytes, 4);
            if let Ok(areas) = UserAreas::from_bytes(&bytes) {
                assert_eq!(areas.to_bytes(), bytes, "byte {at}");
                for block in [47, u32::MAX].into_iter().filter(|_| at % 16 == 0) {
                    let _ = started(block, &areas);
                }
            }
        }
    }
    let mut longer = good.clone();
    longer.push(0);
    assert!(UserAreas::from_bytes(&longer).is_err());
    // The length of the value before this change.
    let mut old = good;
    old.drain(404..500);
    seal(&mut old, 4);
    assert!(UserAreas::from_bytes(&old).is_err());
}
