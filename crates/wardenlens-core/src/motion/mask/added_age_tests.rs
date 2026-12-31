//! How long a measured size in an added area holds (#917): somebody who once worked there
//! must not excuse others for ever.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeMap;

use super::super::areas::AreaMark::{Added, Locked};
use super::super::scene::{Dice, block, union};
use super::areas_tests::{edit, hit, restarted};
use super::scenes::{SEVEN_HOURS, mask_from, pass_blocks};
use super::*;

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

fn with_added(added: &CellSet) -> MotionMask {
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Added, *added)]));
    mask
}

/// One slot in which blobs of `size` cells hit these cells.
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

/// The measured size, the size of the added area, and what is expected after 90 blocks.
#[test]
fn a_size_that_nothing_hits_for_90_blocks_falls_to_the_default_or_stays_if_it_is_less() {
    for (measured, width, expected) in [
        (24, 4, 8.0),  // half of 16
        (9, 4, 8.0),   // one more than the default
        (8, 4, 8.0),   // the default
        (2, 4, 2.0),   // less: it must not rise
        (24, 1, 3.0),  // half of 4, but at least 3
        (24, 20, 24.), // half of 80 would hide more
    ] {
        for (mode, other) in [(MODES[0], MODES[1]), (MODES[1], MODES[0])] {
            let area = block(4, 4, width, 4);
            let mut mask = with_added(&area);
            slot(&mut mask, mode, &area, measured);
            pass_blocks(&mut mask, 45);
            mask = restarted(&mask);
            pass_blocks(&mut mask, 45);
            let text = format!("{measured} in {width}x4, {mode:?}");
            for mask in [&mask, &restarted(&mask)] {
                assert_eq!(size(mask, mode, (4, 4)), f32::from(measured), "{text}");
            }
            let default = size(&mask, other, (4, 4));
            pass_blocks(&mut mask, 1);
            for blocks in [0, 1, 200] {
                pass_blocks(&mut mask, blocks);
                for mask in [&mask, &restarted(&mask)] {
                    assert_eq!(size(mask, mode, (4, 4)), expected, "{text}, +{blocks}");
                    assert_eq!(size(mask, other, (4, 4)), default, "{text}, never hit");
                    assert_eq!(*mask.areas().cells(Added), area, "the area stays");
                }
            }
            slot(&mut mask, mode, &area, 24);
            assert_eq!(size(&mask, mode, (4, 4)), 24.0, "{text}, hit again");
        }
    }
}

#[test]
fn one_hit_in_90_blocks_keeps_a_measured_size() {
    for mode in MODES {
        let area = block(4, 4, 4, 4);
        let mut mask = with_added(&area);
        for round in 0..4 {
            slot(&mut mask, mode, &area, 20);
            pass_blocks(&mut mask, 90);
            assert_eq!(size(&mask, mode, (5, 5)), 20.0, "{mode:?} {round}");
            mask = restarted(&mask);
        }
    }
}

/// Single slots do not keep a cell learned, but they keep its size when it is added.
#[test]
fn a_cell_that_is_no_longer_learned_keeps_its_size_from_its_last_hit_on() {
    let area = block(4, 4, 4, 4);
    let mut mask = mask_from(&[hit(&area, 20)], &SEVEN_HOURS, 3);
    mask.edit_areas(&edit(&[(Added, area)]));
    pass_blocks(&mut mask, 60);
    slot(&mut mask, Mode::Day, &area, 20);
    assert_eq!(*mask.learned(Mode::Day), area);
    pass_blocks(&mut mask, 90);
    assert!(mask.learned(Mode::Day).is_empty());
    assert_eq!(size(&mask, Mode::Day, (5, 5)), 20.0);
    pass_blocks(&mut mask, 1);
    assert_eq!(size(&mask, Mode::Day, (5, 5)), 8.0);
}

/// Cloth of 4 cells, and somebody of 20 who once worked beside it.
#[test]
fn an_old_size_follows_what_moves_in_the_same_area_and_does_not_come_back() {
    let (worked, cloth, never) = (block(2, 2, 5, 4), block(9, 2, 2, 2), (12, 5));
    let area = block(2, 2, 11, 4); // 44 cells
    let sizes = |mask: &MotionMask| [(2, 2), (9, 2), never].map(|at| size(mask, Mode::Day, at));
    let mut mask = with_added(&area);
    slot(&mut mask, Mode::Day, &worked, 20);
    slot(&mut mask, Mode::Day, &cloth, 4);
    assert_eq!(sizes(&mask), [20.0, 4.0, 20.0]);
    pass_blocks(&mut mask, 60);
    slot(&mut mask, Mode::Day, &cloth, 4);
    pass_blocks(&mut mask, 31);
    assert_eq!(sizes(&mask), [4.0; 3], "only the cloth was seen lately");
    pass_blocks(&mut mask, 60);
    assert_eq!(sizes(&mask), [4.0; 3], "nothing was, for 90 blocks");
    assert_eq!(sizes(&restarted(&mask)), [4.0; 3]);
}

#[test]
fn a_part_that_is_cut_off_without_a_hit_of_its_own_has_the_default_again() {
    let (left, right) = (block(2, 2, 5, 4), block(8, 2, 5, 4));
    let lock = block(7, 2, 1, 4);
    let mut mask = with_added(&union(&[left, lock, right]));
    slot(&mut mask, Mode::Day, &left, 4);
    let sizes = |mask: &MotionMask| [(2, 2), (12, 5)].map(|at| size(mask, Mode::Day, at));
    assert_eq!(sizes(&mask), [4.0, 4.0]);
    for blocks in [0, 91] {
        pass_blocks(&mut mask, blocks);
        let mut cut = mask.clone();
        cut.edit_areas(&edit(&[(Added, union(&[left, right])), (Locked, lock)]));
        assert_eq!(sizes(&cut), [4.0, 10.0], "{blocks} blocks later");
    }
}

/// The rule, from the size and the date of the hits, for an area that touches no other.
fn expected(area: &CellSet, sizes: &BTreeMap<Cell, (u8, u32)>, now: u32) -> Vec<(Cell, f32)> {
    let measured = |is_late: bool| {
        let all = area.iter().filter_map(|cell| sizes.get(&cell));
        all.filter(move |(_, date)| (now - date <= 90) == is_late)
            .map(|(size, _)| f32::from(*size))
    };
    let half = f32::max(f32::from(u16::try_from(area.len()).unwrap()) / 2.0, 3.0);
    let near = measured(true).reduce(f32::max);
    let near = near.or_else(|| measured(false).reduce(f32::min));
    let shared = near.map_or(half, |size| half.min(size.max(3.0)));
    let of = |cell: Cell| match sizes.get(&cell) {
        Some((size, date)) if now - date <= 90 => f32::from(*size),
        Some((size, _)) => shared.min(f32::from(*size)),
        None => shared,
    };
    area.iter().map(|cell| (cell, of(cell))).collect()
}

/// Hits here and there over years, with restarts. Whatever the order, time alone never
/// makes the size of a cell larger.
#[test]
fn time_alone_never_raises_a_size_whatever_was_hit_before() {
    let areas = [block(1, 1, 3, 2), block(6, 1, 8, 5), block(20, 8, 12, 8)];
    let mut fell = [0; 2];
    for seed in 0..3 {
        let mut dice = Dice::new(917 + seed);
        let mut mask = with_added(&union(&areas));
        let mut dates = [BTreeMap::new(), BTreeMap::new()];
        let mut now = 0;
        for step in 0..25 {
            let mode = usize::from(dice.roll(2) == 0);
            let place = &areas[usize::try_from(dice.roll(3)).unwrap()];
            // Always the same size on a cell, so that it is the usual one.
            let size_of = |cell: Cell| (cell.column() * 3 + cell.row() * 5) % 24 + 1;
            let wanted = u8::try_from(dice.roll(24) + 1).unwrap();
            let cells: CellSet = place.iter().filter(|c| size_of(*c) == wanted).collect();
            slot(&mut mask, MODES[mode], &cells, wanted);
            dates[mode].extend(cells.iter().map(|cell| (cell, (wanted, now))));
            for blocks in [1, dice.roll(40), dice.roll(3) * 30] {
                let before = mask.clone();
                pass_blocks(&mut mask, blocks);
                now += blocks;
                for ((number, mode), area) in MODES
                    .into_iter()
                    .enumerate()
                    .flat_map(|mode| areas.iter().map(move |area| (mode, area)))
                {
                    for (cell, wanted) in expected(area, &dates[number], now) {
                        let found = mask.usual_size(mode, cell).unwrap();
                        assert_eq!(found, wanted, "{seed} {step} {mode:?} {cell:?}");
                        let was = before.usual_size(mode, cell).unwrap();
                        assert!(found <= was, "{seed} {step} {mode:?} {cell:?}");
                        fell[number] += u32::from(found < was);
                    }
                }
            }
            if dice.roll(4) == 0 {
                mask = restarted(&mask);
            }
        }
    }
    assert!(fell.iter().all(|count| *count > 100), "{fell:?}");
}

/// A leaf must not keep the size of a person: only something at least half as large does.
#[test]
fn a_hit_of_less_than_half_the_size_lowers_it_but_does_not_renew_it() {
    // What hits the area 60 blocks after 24 cells did, the size then, 31 blocks later (91
    // after the 24), and 60 more later (91 after the second hit). The default is 22.
    for (second, then, at_91, at_151) in [
        (12, 22.8, 22.8, 22.0),
        (11, 22.7, 11.0, 11.0),
        (4, 22.0, 4.0, 4.0),
        (1, 21.7, 1.0, 1.0),
    ] {
        for mode in MODES {
            let area = block(4, 4, 11, 4);
            let mut mask = with_added(&area);
            slot(&mut mask, mode, &area, 24);
            pass_blocks(&mut mask, 60);
            slot(&mut mask, mode, &area, second);
            let mut check = |blocks, expected: f32| {
                pass_blocks(&mut mask, blocks);
                for mask in [&mask, &restarted(&mask)] {
                    let found = size(mask, mode, (4, 4));
                    let is_right = (found - expected).abs() < 0.01;
                    assert!(is_right, "{second} {mode:?} +{blocks}: {found}, {expected}");
                }
                mask = restarted(&mask);
            };
            check(0, then);
            check(30, then);
            check(1, at_91);
            check(59, at_91);
            check(1, at_151);
        }
    }
}

/// 4 cells on one cell about every 90 blocks, after somebody of 24: the case of the ADR.
#[test]
fn seldom_small_motion_does_not_keep_an_old_size() {
    for width in [4, 11] {
        let area = block(4, 4, width, 4);
        let mut mask = with_added(&area);
        slot(&mut mask, Mode::Day, &area, 24);
        for _ in 0..5 {
            pass_blocks(&mut mask, 90);
            slot(&mut mask, Mode::Day, &block(4, 4, 1, 1), 4);
            pass_blocks(&mut mask, 1);
            for at in [(4, 4), (5, 5)] {
                assert_eq!(size(&mask, Mode::Day, at), 4.0, "{width} {at:?}");
            }
        }
    }
}

/// The size of a learned cell goes on as before, whatever is smaller than half of it.
#[test]
fn a_learned_cell_keeps_its_size_while_small_hits_keep_it_learned() {
    let area = block(4, 4, 4, 4);
    for is_added in [false, true] {
        let mut mask = mask_from(&[hit(&area, 24)], &SEVEN_HOURS, 3);
        if is_added {
            mask.edit_areas(&edit(&[(Added, area)]));
        }
        let mut expected = 24.0;
        for round in 0..3 {
            pass_blocks(&mut mask, 60);
            for _ in 0..3 {
                slot(&mut mask, Mode::Day, &area, 1);
                expected = 0.9 * expected + 0.1;
            }
            mask = restarted(&mask);
            let found = size(&mask, Mode::Day, (5, 5));
            assert!((found - expected).abs() < 0.05, "{round}: {found}");
        }
        pass_blocks(&mut mask, 91);
        assert!(mask.learned(Mode::Day).is_empty());
        let after = mask.usual_size(Mode::Day, Cell::new(5, 5).unwrap());
        assert_eq!(after, is_added.then_some(1.0), "it was small hits only");
    }
}

/// The first hit after the 90 blocks is measured like the first one ever, also when it is
/// large enough to renew the size. One block earlier it is averaged with the old size.
#[test]
fn the_next_hit_after_90_blocks_is_not_averaged_with_the_old_size() {
    let area = block(4, 4, 11, 4); // the default is 22
    for mode in MODES {
        for (next, at_90, at_91) in [(12, 22.8, 12.0), (4, 22.0, 4.0)] {
            for (blocks, expected) in [(90, at_90), (91, at_91), (200, at_91)] {
                let mut mask = with_added(&area);
                slot(&mut mask, mode, &area, 24);
                pass_blocks(&mut mask, blocks);
                for mut mask in [mask.clone(), restarted(&mask)] {
                    slot(&mut mask, mode, &area, next);
                    let found: f32 = size(&mask, mode, (4, 4));
                    let is_right = (found - expected).abs() < 0.01;
                    assert!(is_right, "{next} {mode:?} {blocks}: {found}, {expected}");
                }
            }
        }
    }
}

/// Cloth that is learned is never from long ago for the rest of its area, although only
/// small hits kept it learned for the last 90 blocks.
#[test]
fn a_learned_cell_counts_for_its_area_also_when_its_size_was_not_renewed() {
    let (cloth, area) = (block(4, 4, 4, 4), block(4, 4, 11, 4));
    let mut mask = mask_from(&[hit(&cloth, 24)], &SEVEN_HOURS, 3);
    mask.edit_areas(&edit(&[(Added, area)]));
    for _ in 0..2 {
        pass_blocks(&mut mask, 60);
        for _ in 0..3 {
            slot(&mut mask, Mode::Day, &cloth, 1);
        }
    }
    slot(&mut mask, Mode::Day, &block(12, 4, 1, 1), 3);
    let [learned, small, never] = [(4, 4), (12, 4), (14, 7)].map(|at| size(&mask, Mode::Day, at));
    assert!(learned > 12.0, "{learned}");
    assert_eq!((small, never), (3.0, learned));
}

/// The largest smaller hit is remembered until 127 blocks after the last renewal, and what
/// is stored then is read again at each age, learned or not.
#[test]
fn every_age_of_a_size_is_read_back_and_a_smaller_hit_ends_at_127_blocks() {
    let area = block(4, 4, 4, 4);
    let mut ages = std::collections::BTreeSet::new();
    for seed in 0..6 {
        let mut dice = Dice::new(9173 + seed);
        let mut mask = if seed % 3 == 0 {
            mask_from(&[hit(&area, 24)], &SEVEN_HOURS, 3)
        } else {
            MotionMask::new()
        };
        mask.edit_areas(&edit(&[(Added, area)]));
        for step in 0..40 {
            let mut pick = |of: &[u32]| {
                let at = dice.roll(u32::try_from(of.len()).unwrap());
                of[usize::try_from(at).unwrap()]
            };
            // First a leaf keeps the cells learned, until the age of their size is the last one.
            let (peak, slots, ages_reached) = if step < 4 {
                (1, 3, 0)
            } else {
                let peak = u8::try_from(pick(&[24, 24, 11, 6, 2, 1])).unwrap();
                // 3 slots are an hour with motion, so the two ages of a cell differ.
                (peak, pick(&[0, 1, 3]), pick(&[0, 1, 2, 2, 5]))
            };
            for _ in 0..slots {
                slot(&mut mask, Mode::Day, &area, peak);
            }
            pass_blocks(&mut mask, if step < 4 { 43 } else { 0 });
            // On to some of the ages, or none, and then the next hits.
            let ages_reached = usize::try_from(ages_reached).unwrap();
            for age in [0, 90, 91, 126, 127, 128]
                .into_iter()
                .take(ages_reached + 1)
            {
                let now = u32::from(mask.history.day.cells[4 * 32 + 4].since_hit);
                pass_blocks(&mut mask, if age == 128 { 1 } else { age - now.min(age) });
                let read = restarted(&mask);
                assert_eq!(read.history, mask.history, "{seed} {step}");
                let cell = mask.history.day.cells[4 * 32 + 4];
                let is_learned = !mask.learned(Mode::Day).is_empty();
                assert!(cell.since_hit < 127 || is_learned, "{seed} {step}");
                ages.insert((cell.since_hit, cell.smaller > 0, is_learned));
            }
        }
    }
    for age in [90, 91, 126] {
        assert!(ages.contains(&(age, true, false)), "{age}: {ages:?}");
    }
    assert!(ages.contains(&(127, true, true)), "{ages:?}");
    assert!(ages.contains(&(91, false, false)), "{ages:?}");
}

/// Any hits at any time against the rule as it is written, for an area hit as a whole.
#[test]
fn any_order_of_hits_gives_the_size_of_the_rule() {
    let area = block(4, 4, 4, 4); // the default is 8
    let mut kinds = [0; 4];
    for seed in 0..4 {
        let mut dice = Dice::new(9170 + seed);
        let mut mask = with_added(&area);
        // The size in 1/256 cells, and the hits since it was last renewed with their block.
        let (mut size_now, mut since): (u32, Vec<(u32, u32)>) = (0, Vec::new());
        let mut now = 0;
        for step in 0..40 {
            let peak = [1, 2, 3, 5, 8, 11, 12, 24][usize::try_from(dice.roll(8)).unwrap()];
            slot(&mut mask, Mode::Day, &area, u8::try_from(peak).unwrap());
            if since.first().is_none_or(|(_, renewed)| now - renewed > 90) {
                let small = since.iter().skip(1).map(|(peak, _)| *peak).max();
                let small = small.filter(|_| now - since[0].1 < 127);
                size_now = size_now.min(256 * small.unwrap_or(0));
            }
            if 512 * peak >= size_now {
                since.clear();
            }
            since.push((peak, now));
            size_now = (256 * peak).max((9 * size_now + 256 * peak) / 10);
            let blocks = [0, 1, 36, 45, 60, 91][usize::try_from(dice.roll(6)).unwrap()];
            pass_blocks(&mut mask, blocks);
            now += blocks;
            let own = f32::from(u16::try_from(size_now).unwrap()) / 256.0;
            let small = since.iter().skip(1).map(|(peak, _)| *peak).max();
            let is_late = now - since[0].1 <= 90;
            let expected = match small {
                _ if is_late => own,
                Some(small) => own.min(f32::from(u16::try_from(small).unwrap())).min(8.0),
                None => own.min(8.0),
            };
            kinds[usize::from(is_late) * 2 + usize::from(small.is_some())] += 1;
            assert_eq!(size(&mask, Mode::Day, (5, 5)), expected, "{seed} {step}");
            if dice.roll(3) == 0 {
                mask = restarted(&mask);
            }
        }
    }
    assert!(kinds.iter().all(|count| *count > 5), "{kinds:?}");
}
