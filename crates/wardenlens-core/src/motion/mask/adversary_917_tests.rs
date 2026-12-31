//! Attacks on the age of a measured size in an added area (#917): what comes after the 90
//! blocks, the date of the last hit to the slot, and the update from version 1.

use super::super::areas::AreaMark::{Added, Removed};
use super::super::check_sum::check_sum;
use super::super::scene::{Dice, block};
use super::areas_tests::{edit, hit, restarted};
use super::scenes::pass_blocks;
use super::*;

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

fn with_added(added: &CellSet) -> MotionMask {
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Added, *added)]));
    mask
}

fn slot(mask: &mut MotionMask, mode: Mode, cells: &CellSet, size: u8) {
    let finished = Finished {
        hits: hit(cells, size),
        is_crowded: false,
        blocked: None,
    };
    let _ = mask.learn(mode, &finished, false);
}

fn size(mask: &MotionMask, mode: Mode, (column, row): (u8, u8)) -> f32 {
    let size = mask.usual_size(mode, Cell::new(column, row).unwrap());
    size.unwrap()
}

/// The stored mask as version 1 wrote it, read again with the same areas.
fn updated(mask: &MotionMask) -> MotionMask {
    let stored = mask.to_bytes();
    let mut head = stored[..12].to_vec();
    head[3] = 1;
    let cells: Vec<u8> = stored[16..]
        .chunks(26)
        .flat_map(|cell| cell[..25].to_vec())
        .collect();
    let sum = check_sum(&head, &cells).to_le_bytes();
    let mut new = MotionMask::from_bytes(&[&head[..], &sum[..], &cells[..]].concat()).unwrap();
    let _ = new.restore_areas(mask.areas().clone());
    new
}

/// After the 90 blocks "the cell has the size it would have if it had never been hit". So
/// the next small thing must be measured as the first one is, and not mixed with the old size.
#[test]
fn a_small_hit_after_90_blocks_does_not_bring_the_forgotten_size_back() {
    let place = block(4, 4, 4, 4);
    for mode in MODES {
        for blocks in [91, 200] {
            let mut mask = with_added(&place);
            slot(&mut mask, mode, &place, 24);
            pass_blocks(&mut mask, blocks);
            for mut mask in [mask.clone(), restarted(&mask)] {
                assert_eq!(size(&mask, mode, (4, 4)), 8.0, "forgotten");
                slot(&mut mask, mode, &block(4, 4, 2, 2), 4);
                let found = size(&mask, mode, (4, 4));
                assert!(found <= 8.0, "{mode:?}, {blocks} blocks: {found} cells");
            }
        }
    }
}

/// The same with the first hit after the update of the program.
#[test]
fn a_small_hit_after_the_update_does_not_bring_an_undated_size_back() {
    let place = block(4, 4, 4, 4);
    let mut mask = with_added(&place);
    slot(&mut mask, Mode::Day, &place, 24);
    pass_blocks(&mut mask, 1);
    let mut mask = updated(&mask);
    assert_eq!(size(&mask, Mode::Day, (4, 4)), 8.0, "in doubt it is old");
    slot(&mut mask, Mode::Day, &block(4, 4, 2, 2), 4);
    let found = size(&mask, Mode::Day, (4, 4));
    assert!(found <= 8.0, "{found} cells");
}

/// The first and the last slot of a block count alike, and a restart in any slot changes
/// nothing.
#[test]
fn the_age_is_counted_in_whole_blocks_wherever_in_the_block_the_hit_was() {
    let place = block(4, 4, 4, 4);
    for before in [0, 1, 50, 95] {
        let mut mask = with_added(&place);
        for _ in 0..before {
            slot(&mut mask, Mode::Day, &CellSet::EMPTY, 0);
        }
        slot(&mut mask, Mode::Day, &place, 24);
        let ended = u32::from(before == 95);
        pass_blocks(&mut mask, 90 - ended);
        for step in 0..96 {
            assert_eq!(size(&mask, Mode::Day, (4, 4)), 24.0, "{before} {step}");
            if step % 7 == 0 {
                mask = restarted(&mask);
            }
            slot(&mut mask, Mode::Day, &CellSet::EMPTY, 0);
        }
        assert_eq!(size(&mask, Mode::Day, (4, 4)), 8.0, "{before}");
    }
}

/// Learned cells: the update from version 1 loses none, and they go on in the same way.
#[test]
fn what_was_learned_goes_on_after_the_update_as_if_nothing_had_happened() {
    let mut seen = 0;
    let mut left = 0;
    for seed in 0..3 {
        let mut dice = Dice::new(seed);
        let mut mask = MotionMask::new();
        let places = [block(2, 2, 6, 5), block(12, 8, 7, 4), block(24, 15, 5, 6)];
        for _ in 0..12 {
            for place in &places {
                for _ in 0..3 {
                    slot(&mut mask, Mode::Day, place, 5);
                    slot(&mut mask, Mode::Infrared, place, 7);
                }
            }
            pass_blocks(&mut mask, 1);
        }
        let mut other = updated(&mask);
        for _ in 0..60 {
            for mode in MODES {
                assert_eq!(mask.learned(mode), other.learned(mode));
                assert_eq!(mask.area(mode), other.area(mode));
                seen += mask.learned(mode).len();
                for cell in Cell::all() {
                    assert_eq!(mask.usual_size(mode, cell), other.usual_size(mode, cell));
                }
            }
            let was = mask.learned(Mode::Day).len();
            let place = places[usize::from(dice.roll(4) == 0)];
            let (peak, times) = (u8::try_from(1 + dice.roll(24)).unwrap(), dice.roll(5));
            let blocks = dice.roll(20);
            for mask in [&mut mask, &mut other] {
                for _ in 0..times {
                    slot(mask, Mode::Day, &place, peak);
                }
                pass_blocks(mask, blocks);
            }
            left += was.saturating_sub(mask.learned(Mode::Day).len());
        }
    }
    assert!(seen > 1000 && left > 0, "{seen} {left}");
}

/// The way out of the ADR: saved as removed, then added again, before and after 90 blocks.
#[test]
fn an_area_that_was_removed_and_added_again_has_its_default_in_both_modes() {
    let place = block(4, 4, 4, 4);
    for blocks in [0, 90, 91] {
        let mut mask = with_added(&place);
        for mode in MODES {
            slot(&mut mask, mode, &place, 24);
        }
        pass_blocks(&mut mask, blocks);
        mask.edit_areas(&edit(&[(Removed, place)]));
        mask = restarted(&mask);
        mask.edit_areas(&edit(&[(Added, place)]));
        for mode in MODES {
            assert_eq!(size(&mask, mode, (4, 4)), 8.0, "{blocks}");
            slot(&mut mask, mode, &place, 4);
            assert_eq!(size(&mask, mode, (4, 4)), 4.0, "{blocks}: a first hit");
        }
    }
}

/// Every pair of ages with a right check sum, in version 2: refused, or it goes on in an
/// added area until its size is old, and can be read again on the way.
#[test]
fn every_forged_age_is_refused_or_goes_on_in_an_added_area() {
    let place = block(0, 0, 2, 2);
    let mut good = 0;
    for idle in [0, 1, 41, 42, 89, 90, 91, 92, 255] {
        for age in [0, 1, 41, 42, 89, 90, 91, 92, 254, 255] {
            let mut stored = MotionMask::new().to_bytes();
            (stored[16 + 22], stored[16 + 23], stored[16 + 25]) = (24, idle, age);
            if let Some(hours) = stored[16..37].get_mut(usize::from(idle / 2)) {
                *hours = if idle % 2 == 0 { 1 } else { 0x10 };
            }
            let sum = check_sum(&stored[..12], &stored[16..]).to_le_bytes();
            stored[12..16].copy_from_slice(&sum);
            let read = MotionMask::from_bytes(&stored);
            // An age of 91 is also that of a cell whose smaller hits have ended. 254 and 255 are
            // 126 and 127 blocks with a smaller hit of 8 cells.
            let is_possible =
                idle <= 91 && (age <= idle || matches!(age, 91 | 254 | 255)) && idle != 0;
            // Idle 0 is the running block, whose hour is not over: impossible at hour 0.
            assert_eq!(read.is_ok(), is_possible, "{idle} {age}");
            let Ok(mut mask) = read else { continue };
            good += 1;
            mask.edit_areas(&edit(&[(Added, place)]));
            for blocks in 0..=92_u32.saturating_sub(age.into()) {
                let is_late = u32::from(age) + blocks <= 90;
                let expected = if is_late { 24.0 } else { 3.0 };
                let found = size(&mask, Mode::Day, (0, 0));
                assert_eq!(found, expected, "{idle} {age} {blocks}");
                // At times, and at each block around the limit.
                if blocks % 16 == 0 || u32::from(age) + blocks >= 89 {
                    mask = restarted(&mask);
                }
                pass_blocks(&mut mask, 1);
            }
        }
    }
    assert!(good > 20, "{good}");
}
