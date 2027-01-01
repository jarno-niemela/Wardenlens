//! Attacks on the cells that are not watched (#942): who comes out of them into a place with usual motion, what moved there
//! before the event, and whether anything of them is left once they are watched again.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::areas::{AreaMark, AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::scenes::{Clip, QUIET, area, clip};
use super::super::scene::block;
use super::stage::*;
use super::*;

fn road() -> CellSet {
    block(0, 14, 32, 6)
}

fn not_watched(mask: &mut MotionMask, cells: &CellSet) {
    let marks = cells
        .iter()
        .map(|c| (AreaMark::NotWatched, c.column().into(), c.row().into()));
    mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
}

/// The plant in columns 4 to 9, rows 9 to 13, right beside the road.
fn mask() -> MotionMask {
    let mut mask = plant_mask();
    not_watched(&mut mask, &road());
    mask
}

/// Somebody of 2 x 4 cells walks along the road, turns to the plant and stays there, all of him in watched cells.
fn from_the_road_to_the_plant() -> Clip {
    clip(80, |k| {
        let column = (16.0 - k / 2.0).max(6.0);
        let row = (15.0 - (k - 20.0).max(0.0) / 4.0).max(10.0);
        area(column, row, 2, 4)
    })
}

/// He reaches from the cells that are not watched into watched ones and stays there for 8 s: he is shown, as he was before the
/// road was drawn.
#[test]
fn who_comes_from_the_road_into_a_place_with_usual_motion_is_shown() {
    let person = from_the_road_to_the_plant();
    let last = person.last().unwrap();
    assert_eq!(
        (last.len(), last.count_in(&road())),
        (8, 0),
        "he stands in watched cells"
    );
    assert_eq!(judged(&plant_mask(), &person), REAL, "without the area");
    let verdict = judged(&mask(), &person);
    assert!(
        matches!(verdict, Verdict::Real | Verdict::None),
        "{verdict:?}"
    );
}

/// Half of him stays on the road, the other half is at the plant.
#[test]
fn who_stands_half_on_the_road_and_half_in_usual_motion_is_shown() {
    let person = clip(40, |k| area(6.0 + (k / 4.0).floor() % 2.0, 12.0, 2, 5));
    assert_eq!(judged(&plant_mask(), &person), REAL, "without the area");
    let verdict = judged(&mask(), &person);
    assert!(
        matches!(verdict, Verdict::Real | Verdict::None),
        "{verdict:?}"
    );
}

/// A car has passed and is gone a second before the camera reports somebody whom the analysis does not see. In the event itself
/// nothing moved anywhere, which proves nothing.
#[test]
fn a_car_that_was_gone_before_the_event_hides_no_event_without_motion() {
    let mut stage = Stage::ready(mask());
    stage.play(&[block(10, 15, 6, 4); 5]);
    stage.play(&[QUIET; 5]);
    stage.open(1);
    stage.play(&[QUIET; 40]);
    stage.close(1);
    stage.play(&[QUIET; 3]);
    assert_eq!(stage.verdict(1), NONE, "{:?}", stage.last(1));
}

/// ADR 0017 section 5: "with both, the reason is `usual_motion`". Else the Recent page says that everything moved in the area that is
/// not watched, and that changing it helps.
#[test]
fn the_reason_is_usual_motion_if_both_moved_whichever_came_first() {
    let (car, plant) = (vec![block(10, 15, 6, 4); 10], plant(20));
    for frames in [[plant.clone(), car.clone()], [car, plant]] {
        assert_eq!(judged(&mask(), &frames.concat()), USUAL);
    }
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u8) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        u8::try_from(self.0 % u64::from(sides)).unwrap()
    }
}

/// Areas come and go for a while, with things moving and the light changing. Once every cell is watched again and the look-back is
/// over, the judge finds what one finds that never knew an area.
#[test]
fn nothing_is_left_of_areas_that_were_taken_away() {
    let mut found = std::collections::HashSet::new();
    for seed in 1..=150_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (mut used, mut fresh) = (Stage::ready(plant_mask()), Stage::ready(plant_mask()));
        for _ in 0..6 {
            let cells = block(
                dice.roll(20),
                dice.roll(14),
                1 + dice.roll(12),
                1 + dice.roll(10),
            );
            not_watched(&mut used.mask, &cells);
            for _ in 0..12 {
                let moved = block(
                    dice.roll(26),
                    dice.roll(18),
                    1 + dice.roll(6),
                    1 + dice.roll(6),
                );
                let shot = match dice.roll(8) {
                    0 => Shot::WarmUp,
                    1 => Shot::LightStep,
                    2 => Shot::Settling(moved),
                    _ => Shot::Cells(moved),
                };
                used.show(shot);
                fresh.show(shot);
            }
        }
        not_watched(&mut used.mask, &QUIET);
        // Longer than a way is remembered.
        for stage in [&mut used, &mut fresh] {
            stage.play(&[QUIET; 90]);
            stage.open(1);
        }
        let (left, top) = (dice.roll(24), dice.roll(18));
        let (right, size) = (f64::from(dice.roll(3)) / 4.0, 1 + i32::from(dice.roll(4)));
        let frames = clip(25, |k| {
            area(f64::from(left) + right * k, f64::from(top), size, 2)
        });
        for stage in [&mut used, &mut fresh] {
            stage.play(&frames);
            stage.close(1);
            stage.play(&[QUIET; 3]);
        }
        assert_eq!(used.out, fresh.out, "seed {seed}");
        found.insert(fresh.last(1));
    }
    assert!(found.len() > 1, "{found:?}");
}
