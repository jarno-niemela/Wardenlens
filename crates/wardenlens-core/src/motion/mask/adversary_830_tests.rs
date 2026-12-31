//! Attacks on the user areas (#830): what happens to them over many blocks and restarts.

use super::super::areas::AreaMark::{Added, Locked, Removed};
use super::super::areas::FilterSwitch;
use super::super::scene::{Dice, block};
use super::scenes::{QUIET, all_hit};
use super::*;

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

fn edit(marks: &[(AreaMark, CellSet)]) -> AreasEdit {
    let mut all = Vec::new();
    for (mark, cells) in marks {
        let cells = cells.iter();
        all.extend(cells.map(|c| (*mark, c.column().into(), c.row().into())));
    }
    AreasEdit::new(all, FilterSwitch::On).unwrap()
}

fn slot(mask: &mut MotionMask, mode: Mode, cells: &CellSet, size: u8) -> SlotEnd {
    let mut hits = all_hit(0);
    for (cell, peak) in Cell::all().zip(hits.as_flattened_mut()) {
        *peak = if cells.contains(cell) { size } else { 0 };
    }
    let finished = Finished {
        hits,
        is_crowded: false,
        blocked: None,
    };
    mask.learn(mode, &finished, false)
}

fn restarted(mask: &MotionMask) -> MotionMask {
    let mut back = MotionMask::from_bytes(&mask.to_bytes()).unwrap();
    let areas = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();
    assert!(!back.restore_areas(areas), "nothing changed");
    back
}

/// ADR 0017 section 4: "Until its cells have been hit, their usual size is half the cells
/// of the connected added area", and after that it is what was measured. Cloth that moves
/// in two slots of every hour never makes an hour with motion. That is the place a user
/// adds by hand, because it is never learned.
#[test]
fn an_added_cell_that_was_hit_keeps_its_measured_size_over_the_end_of_a_block() {
    let place = block(8, 6, 10, 8);
    let cell = Cell::new(10, 8).unwrap();
    for mode in MODES {
        let mut mask = MotionMask::new();
        mask.edit_areas(&edit(&[(Added, place)]));
        assert_eq!(mask.usual_size(mode, cell), Some(40.0), "never hit");
        let mut wrong = Vec::new();
        for number in 0..3 * 96 {
            let cells = if number % 12 < 2 { place } else { QUIET };
            let _ = slot(&mut mask, mode, &cells, 9);
            let size = mask.usual_size(mode, cell);
            if size != Some(9.0) {
                wrong.push((number, size));
            }
        }
        assert!(wrong.is_empty(), "{mode:?}: {wrong:?}");
    }
}

/// Random edits, motion and looks over 48 blocks. Beside the mask that runs on there is
/// one that is stored and read after every step.
#[test]
fn a_mask_that_is_restarted_after_every_step_is_the_same_as_one_that_runs_on() {
    let mut expired = 0;
    {
        let seed = 1;
        let mut dice = Dice::new(seed * 77 + 5);
        let mut any = move |most: u32| u8::try_from(dice.roll(most)).unwrap();
        let mut mask = MotionMask::new();
        let mut other = MotionMask::new();
        let mut locked = QUIET;
        for step in 0..48 {
            let mut place = || block(any(26), any(18), any(6) + 1, any(6) + 1);
            let [a, b, c, moving] = [place(), place(), place(), place()];
            if [0, 2, 45, 46].contains(&step) {
                locked = a;
                let removed = b.difference(&a);
                let added = c.difference(&a).difference(&b);
                let marks = edit(&[(Added, added), (Locked, locked), (Removed, removed)]);
                mask.edit_areas(&marks);
                other.edit_areas(&marks);
            }
            if step % 13 == 0 {
                assert_eq!(mask.see(Mode::Day, &moving), other.see(Mode::Day, &moving));
            }
            let mode = MODES[usize::from(any(2))];
            let moving = if any(3) == 0 {
                moving
            } else {
                block(10, 8, 9, 9)
            };
            let had = *mask.areas().cells(Removed);
            for number in 0..96 {
                let cells = if number < 36 { moving } else { QUIET };
                let ends = [&mut mask, &mut other].map(|m| slot(m, mode, &cells, 5));
                assert_eq!(ends[0], ends[1]);
            }
            expired += u32::from(*mask.areas().cells(Removed) != had);
            other = restarted(&other);
            assert_eq!(mask.areas(), other.areas(), "{seed} {step}");
            assert_eq!(mask.history, other.history, "{seed} {step}");
            for mode in MODES {
                assert!(!mask.area(mode).intersects(&locked));
                assert!(!mask.area(mode).intersects(mask.areas().cells(Removed)));
            }
        }
    }
    assert!(expired > 0, "no mark was ever over");
}

/// A start-over that keeps the areas (section 12) and a damaged mask are the same here.
#[test]
fn areas_on_a_new_mask_are_as_on_their_first_day() {
    let (added, removed, locked) = (block(2, 2, 4, 3), block(12, 2, 3, 3), block(20, 2, 3, 3));
    let mut mask = MotionMask::new();
    for _ in 0..96 * 5 {
        let _ = slot(&mut mask, Mode::Day, &block(2, 2, 24, 3), 4);
    }
    mask.edit_areas(&edit(&[
        (Added, added),
        (Removed, removed),
        (Locked, locked),
    ]));
    let revision = mask.areas().revision();
    assert!(!mask.new_cells(Mode::Day).is_empty());

    let mut new = MotionMask::new();
    assert!(new.restore_areas(mask.areas().clone()));
    assert!(new.new_cells(Mode::Day).is_empty());
    assert_eq!(new.areas().revision(), revision);
    assert_eq!(new.area(Mode::Day), added.grown());
    assert_eq!(
        new.usual_size(Mode::Day, Cell::new(3, 3).unwrap()),
        Some(6.0)
    );
    for number in 0..42 * 96 {
        assert_eq!(*new.areas().cells(Removed), removed, "{number}");
        let _ = slot(&mut new, Mode::Day, &removed, 4);
    }
    assert!(new.areas().cells(Removed).is_empty());
    assert_eq!(*new.areas().cells(Locked), locked);
}
