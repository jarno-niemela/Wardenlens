//! Narrow slits and full diagonals, known gaps (ADR 0017, residual risk 3). In a
//! slit of 1 cell the centre does not move, so a track has no direction and a
//! chain reaches 3 cells only.
use super::super::grid::Cell;
use super::super::scene::Dice;
use super::scenes::*;

/// Accepted: boards that show 1 cell and hide 3.
#[test]
fn gap_people_behind_boards_with_narrow_slits_can_be_learned() {
    for (size, speed) in [((2, 5), 0.25), ((3, 6), 0.4), ((2, 5), 0.7), ((4, 6), 0.7)] {
        let person = behind_posts(size, (1, 3), speed);
        let learned = traffic(&spread(5, || person.clone()));
        assert!(is_hidden(&learned, &person), "{size:?} at {speed}");
    }
}

/// With somebody else each time (4 or 5 cells wide), 8 per slot.
#[test]
fn gap_different_people_behind_boards_with_narrow_slits_can_be_hidden() {
    let mut dice = Dice::new(77);
    let mut walk = || {
        let size = (
            4 + dice.roll(2).cast_signed(),
            5 + dice.roll(2).cast_signed(),
        );
        let mut clip = behind_posts(size, (1, 3), between(&mut dice, 0.2, 1.0));
        if dice.roll(2) == 0 {
            clip.reverse();
        }
        clip
    };
    let slots: Vec<_> = (0..6).flat_map(|_| hits(&spread(8, &mut walk))).collect();
    let learned = learned_from(&slots, &SEVEN_HOURS, 3);
    let hidden = (0..20).filter(|_| is_hidden(&learned, &walk())).count();
    assert!(hidden > 0, "of 20; {} cells", learned.len());
}

/// Equal people who walk down a full diagonal behind posts that show 3 cells and
/// hide 4.
#[test]
fn gap_equal_people_on_a_diagonal_behind_posts_can_be_learned() {
    let gaps = Cell::all().filter(|cell| cell.column() % 7 < 3).collect();
    let person = clip(120, |k| {
        let place = 0.3_f64.mul_add(k, -4.0);
        overlap(&area(place, place, 2, 4), &gaps)
    });
    let learned = traffic(&spread(5, || person.clone()));
    assert!(is_hidden(&learned, &person), "{} cells", learned.len());
}
