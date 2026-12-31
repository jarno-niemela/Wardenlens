//! Whom a size that was forgotten after 90 blocks hides again (#917).

use super::super::areas::AreaMark::Added;
use super::super::areas::{AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::scenes::{Clip, area, clip, live, pass_blocks};
use super::super::scene::block;
use super::stage::*;
use super::*;

fn slot_of(cells: &CellSet, size: u8) -> [[u8; 32]; 24] {
    let mut hits = [[0; 32]; 24];
    for cell in cells.iter() {
        hits[usize::from(cell.row())][usize::from(cell.column())] = size;
    }
    hits
}

/// Somebody of 20 cells worked in an area of 16. 91 blocks later the next one of 20 cells
/// is shown. One slot in which a leaf of 4 cells moves there must not hide him again.
#[test]
fn a_leaf_does_not_hide_somebody_again_after_the_old_size_was_forgotten() {
    let place = block(8, 8, 4, 4);
    let marks = place.iter();
    let marks = marks.map(|c| (Added, c.column().into(), c.row().into()));
    let edit = AreasEdit::new(marks.collect::<Vec<_>>(), FilterSwitch::On).unwrap();
    let leaf = slot_of(&block(9, 9, 2, 2), 4);
    let next: Clip = clip(40, |k| area(8.0 + (k / 3.0).floor() % 2.0, 7.0, 4, 5));

    let mut never = MotionMask::new();
    never.edit_areas(&edit);
    live(&mut never, &[leaf]);
    assert_eq!(judged(&never, &next), REAL, "only the leaf was ever there");

    let mut mask = MotionMask::new();
    mask.edit_areas(&edit);
    live(&mut mask, &[slot_of(&place, 20)]);
    assert_eq!(judged(&mask, &next), USUAL, "the size of the worker");
    pass_blocks(&mut mask, 91);
    assert_eq!(judged(&mask, &next), REAL, "forgotten");
    live(&mut mask, &[leaf]);
    assert_eq!(judged(&mask, &next), REAL, "after one slot with a leaf");
}

/// The largest person that is hidden, as the table of ADR 0017 section 4 says it: the
/// blob touches the area in every frame and covers `size` cells.
#[test]
fn the_largest_person_that_is_hidden_is_the_one_of_the_table() {
    // Columns of the area, cloth of 4 cells or not, before and after the 90 blocks.
    for (width, has_cloth, before, after) in
        [(4, false, 48, 16), (11, true, 48, 10), (20, false, 48, 48)]
    {
        let place = block(4, 8, width, 4);
        let marks = place.iter();
        let marks = marks.map(|c| (Added, c.column().into(), c.row().into()));
        let mut mask = MotionMask::new();
        mask.edit_areas(&AreasEdit::new(marks.collect::<Vec<_>>(), FilterSwitch::On).unwrap());
        live(&mut mask, &[slot_of(&place, 24)]);
        let mut old = mask.clone();
        if has_cloth {
            // Often enough that its own cells have its size.
            live(&mut old, &vec![slot_of(&block(4, 8, 2, 2), 4); 40]);
        }
        pass_blocks(&mut old, 90);
        if has_cloth {
            live(&mut old, &[slot_of(&block(4, 8, 2, 2), 4)]);
        }
        pass_blocks(&mut old, 1);
        // Cells beside the grown area would be seen by another rule, so stay inside it.
        let inside: Vec<_> = place.grown().iter().collect();
        for (mask, most) in [(&mask, before), (&old, after)] {
            for size in 5..=inside.len().min(60) {
                // Every second frame one cell less, so that it moves.
                let person: Clip = (0..40)
                    .map(|k| inside.iter().take(size - k / 3 % 2).copied().collect())
                    .collect();
                let hidden = judged(mask, &person) == USUAL;
                assert_eq!(hidden, size <= most, "{width}x4: {size} cells, {most}");
            }
        }
    }
}
