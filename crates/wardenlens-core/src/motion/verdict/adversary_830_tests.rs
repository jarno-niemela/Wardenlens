//! Attacks on what the judge hides in areas of a user (#830).

use super::super::areas::AreaMark::{self, Added, Locked, Removed};
use super::super::areas::{AreasEdit, FilterSwitch};
use super::super::grid::{Cell, CellSet};
use super::super::mask::scenes::{Clip, area, clip, cloth, live};
use super::super::scene::{Dice, block, union};
use super::stage::*;
use super::*;

fn edit(mask: &mut MotionMask, marks: &[(AreaMark, CellSet)]) {
    let mut all = Vec::new();
    for (mark, cells) in marks {
        let cells = cells.iter();
        all.extend(cells.map(|c| (*mark, c.column().into(), c.row().into())));
    }
    mask.edit_areas(&AreasEdit::new(all, FilterSwitch::On).unwrap());
}

/// Cloth of 9 cells moved in two slots of each of the first 8 hours, everywhere in the
/// added area. What is 20 cells large is more than twice that, before and after the block
/// has ended.
#[test]
fn what_is_much_larger_than_measured_is_shown_in_an_added_area_also_in_the_next_block() {
    let place = block(8, 6, 10, 8);
    let mut hit = [[0; 32]; 24];
    for cell in place.iter() {
        hit[usize::from(cell.row())][usize::from(cell.column())] = 9;
    }
    let quiet = [[0; 32]; 24];
    let mut hour = vec![quiet; 12];
    hour[..2].fill(hit);
    let somebody = vec![block(10, 7, 4, 5); 20];
    let verdicts = [7, 8].map(|hours| {
        let mut mask = MotionMask::new();
        edit(&mut mask, &[(Added, place)]);
        live(&mut mask, &hour.repeat(hours));
        assert_eq!(judged(&mask, &cloth(10.0, 20)), USUAL);
        judged(&mask, &somebody)
    });
    assert_eq!(verdicts, [REAL, REAL], "in the block, in the next one");
}

/// Every way in from outside, at many speeds and sizes, alone and beside cloth, into an
/// area in which nothing was measured.
#[test]
fn nobody_who_comes_from_outside_is_hidden_by_an_area_that_was_never_hit() {
    let mut mask = MotionMask::new();
    edit(&mut mask, &[(Added, block(8, 6, 10, 8))]);
    let mut count = 0;
    for (width, height) in [(1, 3), (2, 4), (2, 5), (3, 6)] {
        for speed in [0.2, 0.3, 0.6, 1.0, 1.5] {
            for (dc, dr) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (0.7, 0.7)] {
                // It stops in the middle of the area, 12 cells from where it began.
                let way = |k: f64| (12.0 - speed * k).max(0.0);
                let walk: Clip = clip(90, |k| {
                    area(12.0 - dc * way(k), 8.0 - dr * way(k), width, height)
                });
                let both: Clip = walk
                    .iter()
                    .zip(cloth(9.0, walk.len()))
                    .map(|(a, b)| union(&[*a, b]))
                    .collect();
                for scene in [walk, both] {
                    let name = format!("{width}x{height} {speed} {dc},{dr}");
                    assert_ne!(judged(&mask, &scene), USUAL, "{name}");
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, 200);
}

/// Whatever is added around it: something that touches a locked or removed cell in 3
/// frames is never hidden.
#[test]
fn what_touches_a_locked_or_removed_cell_in_three_frames_is_never_filtered() {
    let mut dice = Dice::new(830);
    let mut hidden_without_marks = 0;
    for _ in 0..150 {
        let mut any = |most: u32| u8::try_from(dice.roll(most)).unwrap();
        let place = block(6 + any(4), 6 + any(4), 12, 8);
        let at = Cell::new(12 + any(4), 11 + any(2)).unwrap();
        let kind = if any(2) == 0 { Locked } else { Removed };
        let (left, up) = (any(3), any(3));
        let blob = block(at.column() - left, at.row() - up, 3, 3);
        assert!(blob.contains(at));
        let mut open = MotionMask::new();
        edit(&mut open, &[(Added, place)]);
        hidden_without_marks += u32::from(judged(&open, &[blob; 3]) == USUAL);
        let own = CellSet::from_iter([at]);
        let mut mask = MotionMask::new();
        edit(&mut mask, &[(Added, place.difference(&own)), (kind, own)]);
        assert_ne!(judged(&mask, &[blob; 3]), USUAL, "{kind:?} {at:?}");
    }
    assert!(hidden_without_marks > 100, "{hidden_without_marks}");
}
