//! Attacks on "only a hit of at least half the size renews it" (#917, round 2).

use super::super::areas::AreaMark::{Added, Locked, Removed};
use super::super::scene::{Dice, block};
use super::areas_tests::{edit, hit, restarted};
use super::scenes::{SEVEN_HOURS, mask_from, pass_blocks};
use super::*;

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

fn slot(mask: &mut MotionMask, mode: Mode, cells: &CellSet, size: u8) {
    let finished = Finished {
        hits: hit(cells, size),
        is_crowded: false,
        blocked: None,
    };
    let _ = mask.learn(mode, &finished, false);
}

fn pick<T: Copy>(dice: &mut Dice, of: &[T]) -> T {
    of[usize::try_from(dice.roll(u32::try_from(of.len()).unwrap())).unwrap()]
}

/// A program that refuses its own stored value would lose all learning. So whatever
/// happened, with learned, added, locked and removed cells, it is read back unchanged.
#[test]
fn every_state_that_a_mask_can_reach_is_read_back() {
    let (mut learned, mut small, mut old) = (0, 0, 0);
    for seed in 0..6 {
        let mut dice = Dice::new(4000 + seed);
        // Half of them begin with learned cells of 24.
        let mut mask = if seed % 2 == 0 {
            mask_from(&[hit(&block(0, 4, 12, 3), 24)], &SEVEN_HOURS, 3)
        } else {
            MotionMask::new()
        };
        for step in 0..34 {
            let mode = MODES[usize::from(dice.roll(3) == 0)];
            let column = u8::try_from(dice.roll(4) * 3).unwrap();
            let place = block(column, 4, 5, 3);
            for _ in 0..dice.roll(8) {
                let peak = u8::try_from(pick(&mut dice, &[1, 2, 5, 11, 12, 24, 7, 3]));
                slot(&mut mask, mode, &place, peak.unwrap());
            }
            if dice.roll(12) == 0 {
                let kind = pick(&mut dice, &[Added, Added, Locked, Removed]);
                mask.edit_areas(&edit(&[(kind, block(2, 4, 7, 3))]));
            }
            pass_blocks(&mut mask, pick(&mut dice, &[0, 0, 1, 1, 2, 30, 89, 91]));
            let read = MotionMask::from_bytes(&mask.to_bytes());
            assert_eq!(read.unwrap().history, mask.history, "{seed} {step}");
            for mode in MODES {
                learned += mask.learned(mode).len();
                for cell in &mask.history.mode(mode).cells {
                    small += usize::from(cell.smaller > 0);
                    old += usize::from(cell.smaller > 0 && cell.since_hit > 90);
                }
            }
        }
    }
    assert!(
        learned > 100 && small > 100 && old > 100,
        "{learned} {small} {old}"
    );
}

/// From the raw list of hits only: a size is never more than twice the largest hit of the
/// last 90 blocks, or the default; never less than the last hit; and never grows by time.
#[test]
fn a_size_is_at_most_twice_what_moved_there_in_the_last_90_blocks() {
    let area = block(4, 4, 4, 4);
    let (mut above, mut recent) = (0, 0);
    for seed in 0..4 {
        let mut dice = Dice::new(seed);
        let mut mask = MotionMask::new();
        mask.edit_areas(&edit(&[(Added, area)]));
        let mode = MODES[usize::from(seed % 2 == 0)];
        let (mut now, mut hits) = (0, Vec::new());
        for step in 0..25 {
            let peak = if dice.roll(6) == 0 {
                24
            } else {
                1 + dice.roll(13)
            };
            slot(&mut mask, mode, &area, u8::try_from(peak).unwrap());
            hits.push((now, f32::from(u8::try_from(peak).unwrap())));
            let of = |mask: &MotionMask| mask.usual_size(mode, Cell::new(5, 5).unwrap()).unwrap();
            assert!(of(&mask) >= hits[step].1, "{seed} {step}");
            let mut was = of(&mask);
            for _ in 0..dice.roll(4) {
                let blocks = dice.roll(50);
                pass_blocks(&mut mask, blocks);
                now += blocks;
                mask = restarted(&mask);
                let late = hits.iter().filter(|(date, _)| now - date <= 90);
                let largest = late.map(|(_, peak)| *peak).fold(0.0, f32::max);
                let size = of(&mask);
                assert!(
                    size <= f32::max(8.0, 2.0 * largest),
                    "{seed} {step}: {size}"
                );
                assert!(size <= was, "{seed} {step}: time raised it");
                above += u32::from(size > 8.0);
                recent += u32::from(largest > 0.0);
                was = size;
            }
        }
    }
    assert!(above > 20 && recent > 20, "{above} {recent}");
}

/// The size of a learned cell is the running mean of before #917, whatever hits it.
#[test]
fn a_learned_cell_has_the_running_mean_of_all_its_hits() {
    let area = block(4, 4, 4, 4);
    let mut fell = 0;
    for seed in 0..4 {
        let mut dice = Dice::new(70 + seed);
        let mut mask = mask_from(&[hit(&area, 24)], &SEVEN_HOURS, 3);
        if seed % 2 == 0 {
            mask.edit_areas(&edit(&[(Added, area)]));
        }
        let mut mean: u32 = 24 * 256;
        for step in 0..24 {
            let peak = 1 + dice.roll(if step % 9 == 8 { 24 } else { 5 });
            pass_blocks(&mut mask, 30 + dice.roll(60));
            for _ in 0..3 {
                slot(&mut mask, Mode::Day, &area, u8::try_from(peak).unwrap());
                mean = ((9 * mean + 256 * peak) / 10).max(256 * peak);
            }
            mask = restarted(&mask);
            assert_eq!(*mask.learned(Mode::Day), area, "{seed} {step}");
            let size = mask
                .usual_size(Mode::Day, Cell::new(5, 5).unwrap())
                .unwrap();
            assert_eq!(size * 256.0, f32::from(u16::try_from(mean).unwrap()));
            let cell = mask.history.day.cells[4 * 32 + 4];
            fell += u32::from(cell.since_hit > 90);
        }
    }
    assert!(fell > 5, "{fell}");
}

/// Cloth of 11 cells moved a few blocks ago, 24 cells moved 91 blocks ago. One leaf must not
/// take away what the cloth gave: "the size is what the hits of that time give".
#[test]
fn a_leaf_after_the_old_size_ended_does_not_undo_what_moved_a_few_blocks_ago() {
    let area = block(4, 4, 6, 4); // the default is 12
    for mode in MODES {
        let size = |mask: &MotionMask| mask.usual_size(mode, Cell::new(5, 5).unwrap()).unwrap();
        let mut mask = MotionMask::new();
        mask.edit_areas(&edit(&[(Added, area)]));
        slot(&mut mask, mode, &area, 24);
        pass_blocks(&mut mask, 89);
        slot(&mut mask, mode, &area, 11);
        pass_blocks(&mut mask, 2);
        assert_eq!(size(&mask), 11.0, "what the cloth gave");
        slot(&mut mask, mode, &area, 1);
        let found = size(&mask);
        assert!(
            found > 9.0,
            "{mode:?}: the cloth moved 2 blocks ago, {found}"
        );
    }
}
