//! Plants and cloth are learned, and the ones that are not (ADR 0017 section 4,
//! "Not learned"). What is not learned only stays visible.

use super::super::scene::Dice;
use super::scenes::*;

/// What 12 hours a day teach in three days, from a few slots that take turns.
fn windy_time(slots: usize, mut next: impl FnMut() -> Clip) -> u32 {
    let slots: Vec<_> = (0..slots).flat_map(|_| hits(&next())).collect();
    learned_from(&slots, &windy_days(), 12).len()
}

#[test]
fn a_hedge_is_learned_when_its_branches_move_one_by_one() {
    let mut dice = Dice::new(3);
    for width in [4, 12] {
        let cells = windy_time(12, || hedge(&mut dice, width, 7.0));
        assert!(cells >= 10, "{width} cells wide: {cells}");
    }
}

/// Accepted: its branches move so close after each other that it looks like
/// something that travels.
#[test]
fn gap_a_hedge_with_many_moving_branches_stays_visible() {
    let mut dice = Dice::new(3);
    assert_eq!(windy_time(6, || hedge(&mut dice, 8, 2.0)), 0);
}

#[test]
fn a_plant_alone_is_learned_and_neighbours_when_they_are_far_apart() {
    let mut dice = Dice::new(5);
    assert_eq!(windy_time(6, || plants(&mut dice, 1, 3.0, 4.0)), 6);
    assert_eq!(windy_time(12, || plants(&mut dice, 2, 12.0, 4.0)), 12);
}

/// Accepted: the wind seems to walk from one to the next.
#[test]
fn gap_plants_that_stand_close_stay_visible() {
    let mut dice = Dice::new(5);
    for apart in [3.0, 4.0, 5.0] {
        let cells = windy_time(6, || plants(&mut dice, 2, apart, 4.0));
        assert_eq!(cells, 0, "{apart} cells apart");
    }
}

#[test]
fn insects_and_rain_do_not_stop_the_learning_of_a_cloth() {
    let mut dice = Dice::new(3);
    for rate in [0.02, 0.1] {
        let gusts: Vec<_> = (0..25).map(|n| (n * 60, cloth(5.0, 40))).collect();
        let mut trained = 0;
        for _ in 0..12 {
            let frames = with_insects(&mut dice, play(1, &gusts), rate);
            trained += u32::from(!hit_cells(&hits(&frames)[0]).is_empty());
        }
        assert!(trained >= 9, "{rate} per frame: {trained} of 12 slots");
    }
}

#[test]
fn the_cloth_beside_a_path_is_learned_without_the_path() {
    let walker = clip(64, |k| area(k / 2.0, 12.0, 2, 4));
    let crossing = play(1, &[(200, walker)]);
    let learned = traffic(&both(&windy(5.0), &crossing));
    assert_eq!(learned, super::super::scene::block(5, 10, 4, 1));
}

/// Accepted: his way belongs to the track of the cloth as long as it goes on.
#[test]
fn gap_a_cloth_that_never_rests_is_not_learned_after_somebody_walked_through_it() {
    let walker = clip(64, |k| area(k / 2.0, 10.0, 2, 4));
    let trained = |pause: usize| {
        let wind = play(
            2,
            &[(0, cloth(5.0, 1000)), (1000 + pause, cloth(5.0, 1900))],
        );
        let slots = hits(&both(&wind, &play(2, &[(300, walker.clone())])));
        !hit_cells(&slots[1]).is_empty()
    };
    assert!(!trained(0));
    assert!(!trained(14), "a pause within a chain");
    assert!(trained(15));
}
