//! How long the largest smaller hit is remembered after the old size ended (#917, round 3).

use super::super::areas::AreaMark::Added;
use super::super::areas::{AreasEdit, FilterSwitch};
use super::super::grid::{Cell, CellSet};
use super::super::mask::scenes::{Clip, area, clip, live, pass_blocks};
use super::super::picture::Mode;
use super::super::scene::{Dice, block};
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

fn pick(dice: &mut Dice, of: &[u32]) -> u32 {
    of[usize::try_from(dice.roll(u32::try_from(of.len()).unwrap())).unwrap()]
}

fn size(mask: &MotionMask) -> f32 {
    mask.usual_size(Mode::Day, Cell::new(9, 9).unwrap())
        .unwrap()
}

/// 24 cells, then 11 one block later, then nothing for a long time. From 127 blocks after
/// the 24 on, cloth of 6 cells must be measured as in an area that was never hit.
#[test]
fn a_smaller_hit_from_years_ago_is_not_renewed_by_small_cloth() {
    let place = block(8, 8, 4, 4);
    let person: Clip = clip(40, |k| area(8.0 + (k / 3.0).floor() % 2.0, 7.0, 4, 5));
    let mut never = added(&place);
    live(&mut never, &[slot_of(&place, 6)]);
    assert_eq!((size(&never), judged(&never, &person)), (6.0, REAL));
    // The 24 were one block earlier: 127 blocks after them the 11 are no longer known.
    for blocks in [125, 126, 200, 1000] {
        let mut mask = added(&place);
        live(&mut mask, &[slot_of(&place, 24)]);
        pass_blocks(&mut mask, 1);
        live(&mut mask, &[slot_of(&place, 11)]);
        pass_blocks(&mut mask, blocks);
        assert_eq!(judged(&mask, &person), REAL, "{blocks}: before the cloth");
        live(&mut mask, &[slot_of(&place, 6)]);
        let found = (size(&mask), judged(&mask, &person));
        let expected = if blocks == 125 {
            (10.5, USUAL)
        } else {
            (6.0, REAL)
        };
        assert_eq!(found, expected, "{blocks} blocks after the 11 cells");
    }
}

/// Main kept the running mean of all hits for ever. No order of hits gives more than that.
#[test]
fn no_order_of_hits_gives_a_larger_size_than_main_did() {
    let place = block(8, 8, 4, 4);
    let mut less = 0;
    for seed in 0..6 {
        let mut dice = Dice::new(300 + seed);
        let mut mask = added(&place);
        let mut mean: u32 = 0;
        for step in 0..40 {
            let peak = pick(&mut dice, &[1, 2, 4, 6, 10, 11, 12, 24]);
            live(&mut mask, &[slot_of(&place, u8::try_from(peak).unwrap())]);
            mean = ((9 * mean + 256 * peak) / 10).max(256 * peak);
            pass_blocks(&mut mask, pick(&mut dice, &[0, 1, 30, 60, 91]));
            let main = f32::from(u16::try_from(mean).unwrap()) / 256.0;
            assert!(size(&mask) <= main, "{seed} {step}");
            less += u32::from(size(&mask) < main);
        }
    }
    assert!(less > 20, "{less}");
}
