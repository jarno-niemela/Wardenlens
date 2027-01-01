//! What the user's own area no longer hides under the rule of the half (#917, round 2).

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

fn added(place: &CellSet) -> MotionMask {
    let marks = place.iter();
    let marks = marks.map(|c| (Added, c.column().into(), c.row().into()));
    let mut mask = MotionMask::new();
    mask.edit_areas(&AreasEdit::new(marks.collect::<Vec<_>>(), FilterSwitch::On).unwrap());
    mask
}

/// Cloth of 10 cells was hidden and moved 2 blocks ago. One slot with a leaf of 1 cell must
/// not make it an event.
#[test]
fn cloth_that_moved_two_blocks_ago_stays_hidden_after_a_leaf() {
    let place = block(8, 8, 6, 4);
    let cloth: Clip = clip(40, |k| area(8.0 + (k / 3.0).floor() % 2.0, 8.0, 5, 2));
    let mut mask = added(&place);
    live(&mut mask, &[slot_of(&place, 24)]);
    pass_blocks(&mut mask, 89);
    live(&mut mask, &[slot_of(&place, 10)]);
    pass_blocks(&mut mask, 2);
    assert_eq!(judged(&mask, &cloth), USUAL, "before the leaf");
    live(&mut mask, &[slot_of(&place, 1)]);
    assert_eq!(judged(&mask, &cloth), USUAL, "after the leaf");
}
