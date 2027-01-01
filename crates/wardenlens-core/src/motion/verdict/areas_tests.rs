//! The judge with areas a user added, removed or locked. Who adds an area must not hide
//! the people there.

use super::super::areas::AreaMark::{self, Added, Locked, Removed};
use super::super::areas::{AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::scenes::{
    Clip, QUIET, area, clip, cloth, hits, live, live_in, mask_from, mask_of, pass_blocks, play,
    windy,
};
use super::super::scene::{block, union};
use super::stage::*;
use super::*;

fn edit(mask: &mut MotionMask, marks: &[(AreaMark, CellSet)]) {
    let mut all = Vec::new();
    for (mark, cells) in marks {
        all.extend(
            cells
                .iter()
                .map(|c| (*mark, c.column().into(), c.row().into())),
        );
    }
    mask.edit_areas(&AreasEdit::new(all, FilterSwitch::On).unwrap());
}

/// Columns 8 to 17, rows 6 to 13, so columns 7 to 18 and rows 5 to 14 are ignored.
const PLACE: fn() -> CellSet = || block(8, 6, 10, 8);

/// A camera with an added place in which nothing moved yet, and one in which cloth
/// moved for one slot, so its size is measured and nothing is learned.
fn added_places() -> [(&'static str, MotionMask); 2] {
    let slot = hits(&play(1, &[(0, windy(9.0)), (0, windy(13.0))]));
    [
        ("never hit", MotionMask::new()),
        ("hit", mask_from(&slot, &[0], 1)),
    ]
    .map(|(name, mut mask)| {
        edit(&mut mask, &[(Added, PLACE())]);
        assert!(mask.learned(Mode::Day).is_empty());
        (name, mask)
    })
}

#[test]
fn the_usual_motion_of_an_added_area_is_filtered_at_once() {
    for (name, mask) in added_places() {
        assert_eq!(MaskUse::of(&mask, Mode::Day), MaskUse::Active);
        assert_eq!(judged(&mask, &cloth(9.0, 60)), USUAL, "{name}");
    }
    let mut hit = added_places().map(|(_, mask)| mask);
    let cell = super::super::grid::Cell::new(10, 11).unwrap();
    let sizes = hit.each_mut().map(|mask| mask.usual_size(Mode::Day, cell));
    assert_eq!(
        sizes,
        [Some(40.0), Some(9.0)],
        "the two are different cases"
    );
}

/// Somebody of 2x5 cells, with the cloth and without. The code of the API is part of
/// what is promised.
#[test]
fn nobody_who_walks_into_out_of_or_through_an_added_area_is_filtered() {
    let person = |column: f64| area(column, 8.0, 2, 5);
    let walks: [(&str, Clip, Verdict, u8); 5] = [
        (
            "into it, and stays",
            clip(80, |k| person((26.0 - k / 4.0).max(12.0))),
            REAL,
            2,
        ),
        (
            "out of it, after standing there",
            clip(80, |k| person((k / 4.0 - 5.0).max(0.0) + 12.0)),
            REAL,
            2,
        ),
        ("through it", clip(120, |k| person(k / 4.0)), REAL, 2),
        (
            "through it from above",
            clip(90, |k| area(12.0, k / 4.0 - 5.0, 2, 5)),
            REAL,
            2,
        ),
        (
            "through it, seen only inside",
            clip(40, |k| person(7.0 + k / 4.0)),
            NONE,
            0,
        ),
    ];
    for (name, mask) in added_places() {
        for (way, person, expected, code) in &walks {
            let beside: Clip = person
                .iter()
                .zip(cloth(9.0, person.len()))
                .map(|(person, cloth)| union(&[*person, cloth]))
                .collect();
            assert_eq!(judged(&mask, person), *expected, "{way}, {name}");
            assert_eq!(expected.code(), *code);
            let verdict = judged(&mask, &beside);
            assert!(verdict == REAL || verdict == NONE, "{way}, {name}, cloth");
        }
    }
}

/// Who drifts a few cells inside the area and touches the cloth is one track with it,
/// whose centre moves less than he does (ADR 0017, residual risk 2). Then the size tells: 19
/// cells are too many where 9 are usual. Only an area in which nothing was ever hit expects
/// up to half of its cells, here 40, and hides him.
#[test]
fn who_stays_beside_the_cloth_is_shown_once_anything_was_hit_in_the_added_area() {
    let cloth = cloth(9.0, 45);
    let mut never_hit = MotionMask::new();
    edit(&mut never_hit, &[(Added, PLACE())]);
    let mut hit = never_hit.clone();
    live(&mut hit, &hits(&windy(9.0)));
    let mut next_block = hit.clone();
    live(&mut next_block, &vec![[[0; 32]; 24]; 96]);
    let mut restarted = MotionMask::from_bytes(&next_block.to_bytes()).unwrap();
    let _ = restarted.restore_areas(next_block.areas().clone());
    let table = vec![
        ("never hit", never_hit, USUAL),
        ("hit in one slot", hit, REAL),
        ("a block later", next_block, REAL),
        ("restarted", restarted, REAL),
        ("learned", mask_of(&PLACE(), 9), REAL),
    ];
    for (width, height) in [(2, 5), (5, 6)] {
        let person = clip(45, |k| area(9.0 + k / 10.0, 8.0, width, height));
        let pairs = person.iter().zip(&cloth);
        let beside: Clip = pairs.map(|(a, b)| union(&[*a, *b])).collect();
        for (name, mask, expected) in &table {
            assert_eq!(judged(mask, &cloth), USUAL, "{name}");
            let verdict = judged(mask, &beside);
            assert_eq!(verdict, *expected, "{width}x{height}, {name}");
        }
    }
}

/// The price of it (ADR 0017 section 4): in an area where 4 cells are usual, up to 10 are
/// filtered, until a slot has trained the larger cloth.
#[test]
fn a_second_larger_cloth_in_an_added_area_is_shown_until_a_slot_has_trained_it() {
    let small = vec![block(9, 7, 2, 2); 20];
    let large = vec![block(13, 9, 4, 3); 20];
    let hit = |cells: CellSet, size| {
        let mut hits = [[0; 32]; 24];
        for cell in cells.iter() {
            hits[usize::from(cell.row())][usize::from(cell.column())] = size;
        }
        hits
    };
    let mut mask = MotionMask::new();
    edit(&mut mask, &[(Added, PLACE())]);
    assert_eq!(judged(&mask, &large), USUAL, "never hit");
    live(&mut mask, &[hit(block(9, 7, 2, 2), 4)]);
    assert_eq!(judged(&mask, &small), USUAL);
    assert_eq!(judged(&mask, &large), REAL);
    live(&mut mask, &[hit(block(13, 9, 4, 3), 12)]);
    assert_eq!(judged(&mask, &large), USUAL);
}

/// 12 added cells: half of them is 6, so up to 12 cells are usual. Of 4 it is 3, so 9.
#[test]
fn what_is_much_larger_than_an_added_area_expects_is_real() {
    let judge = |added: CellSet, blob: CellSet| {
        let mut mask = MotionMask::new();
        edit(&mut mask, &[(Added, added)]);
        assert!(blob.difference(&mask.area(Mode::Day)).is_empty());
        judged(&mask, &[blob; 20])
    };
    let (middle, small) = (block(8, 8, 4, 3), block(8, 8, 2, 2));
    assert_eq!(judge(middle, block(8, 8, 4, 3)), USUAL, "12 of 12");
    let thirteen = union(&[block(8, 8, 4, 3), block(12, 8, 1, 1)]);
    assert_eq!(judge(middle, thirteen), REAL, "13 of 12");
    assert_eq!(judge(small, block(7, 7, 3, 3)), USUAL, "9 of 9");
    let ten = union(&[block(7, 7, 3, 3), block(10, 7, 1, 1)]);
    assert_eq!(judge(small, ten), REAL, "10 of 9");
}

#[test]
fn a_locked_door_in_a_learned_area_is_never_filtered() {
    let mut mask = plant_mask();
    let at_the_door = vec![block(8, 10, 2, 2); 20];
    assert_eq!(judged(&mask, &at_the_door), USUAL);
    edit(&mut mask, &[(Locked, block(8, 9, 2, 5))]);
    assert_eq!(judged(&mask, &at_the_door), REAL);
    let beside = vec![block(5, 10, 3, 3); 20];
    assert_eq!(judged(&mask, &beside), USUAL);
}

/// The size of a large motion that is learned in a locked cell excuses nobody beside it.
#[test]
fn a_locked_cell_does_not_make_somebody_beside_it_usual() {
    let slot = |cells: CellSet, size: u8| {
        let mut hits = [[0; 32]; 24];
        for cell in cells.iter() {
            hits[usize::from(cell.row())][usize::from(cell.column())] = size;
        }
        hits
    };
    let (small, large) = (block(4, 4, 6, 4), block(10, 4, 6, 4));
    let slots = [[slot(small, 3); 3], [slot(large, 20); 3]];
    let hours: Vec<_> = (0..35).collect();
    let mut mask = mask_from(slots.as_flattened(), &hours, 6);
    let person = vec![block(5, 4, 5, 3); 20];
    assert_eq!(judged(&mask, &person), USUAL);
    edit(&mut mask, &[(Locked, large)]);
    assert_eq!(judged(&mask, &person), REAL);
}

#[test]
fn a_removed_area_is_shown_from_the_next_frame_on() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(10));
    assert_eq!(stage.verdict(1), USUAL);
    edit(&mut stage.mask, &[(Removed, block(5, 10, 4, 3))]);
    stage.play(&plant(3));
    assert_eq!(stage.verdict(1), REAL);
}

/// 14x10 added cells have an area of 192, a quarter of the picture.
#[test]
fn a_quarter_of_the_picture_is_counted_on_the_effective_mask() {
    let wide = block(8, 8, 14, 10);
    let corner = block(0, 0, 1, 1);
    let motion: Clip = vec![block(10, 10, 3, 3); 20];
    let table = vec![
        ("added", MotionMask::new(), vec![(Added, wide)], 192),
        (
            "added and more",
            MotionMask::new(),
            vec![(Added, union(&[wide, corner]))],
            196,
        ),
        (
            "learned and added",
            mask_of(&corner, 9),
            vec![(Added, wide)],
            196,
        ),
        (
            "with 3 locked cells",
            MotionMask::new(),
            vec![
                (Added, union(&[wide, corner])),
                (Locked, block(1, 0, 1, 2)),
                (Removed, block(0, 1, 1, 1)),
            ],
            193,
        ),
        (
            "with 4 locked and removed cells",
            mask_of(&corner, 9),
            vec![
                (Added, wide),
                (Locked, block(0, 0, 2, 1)),
                (Removed, block(0, 1, 2, 1)),
            ],
            192,
        ),
    ];
    for (name, mut mask, marks, cells) in table {
        edit(&mut mask, &marks);
        assert_eq!(mask.area(Mode::Day).len(), cells, "{name}");
        let (used, verdict) = if cells <= 192 {
            (MaskUse::Active, USUAL)
        } else {
            (MaskUse::TooLarge, NONE)
        };
        assert_eq!(MaskUse::of(&mask, Mode::Day), used, "{name}");
        assert_eq!(judged(&mask, &motion), verdict, "{name}");
    }
}

/// Somebody of 20 cells worked in an area of 16, and a leaf moves there now and then. The
/// next one of 20 is hidden for 90 blocks and then never again (#917).
#[test]
fn a_leaf_does_not_keep_the_next_person_hidden_after_90_blocks_in_either_mode() {
    let place = block(8, 8, 4, 4);
    let slot = |cells: CellSet, size: u8| {
        let mut hits = [[0; 32]; 24];
        for cell in cells.iter() {
            hits[usize::from(cell.row())][usize::from(cell.column())] = size;
        }
        hits
    };
    let next: Clip = clip(40, |k| area(8.0 + (k / 3.0).floor() % 2.0, 7.0, 4, 5));
    for mode in [Mode::Day, Mode::Infrared] {
        let verdict = |mask: &MotionMask| {
            let mut stage = Stage::new(mask.clone());
            stage.mode = mode;
            stage.play(&[QUIET; 40]);
            stage.open(1);
            stage.play(&next);
            stage.play(&[QUIET; 25]);
            stage.close(1);
            stage.play(&[QUIET; 3]);
            stage.verdict(1)
        };
        let restarted = |mask: &MotionMask| {
            let mut back = MotionMask::from_bytes(&mask.to_bytes()).unwrap();
            assert!(!back.restore_areas(mask.areas().clone()));
            back
        };
        let mut mask = MotionMask::new();
        edit(&mut mask, &[(Added, place)]);
        assert_eq!(verdict(&mask), REAL, "{mode:?}, the default is 8");
        live_in(&mut mask, mode, &[slot(place, 20)]);
        for _ in 0..2 {
            pass_blocks(&mut mask, 45);
            live_in(&mut mask, mode, &[slot(block(9, 9, 2, 2), 4)]);
            mask = restarted(&mask);
        }
        assert_eq!(verdict(&mask), USUAL, "{mode:?}, 90 blocks");
        for _ in 0..3 {
            pass_blocks(&mut mask, 1);
            mask = restarted(&mask);
            assert_eq!(verdict(&mask), REAL, "{mode:?}, old");
            live_in(&mut mask, mode, &[slot(block(9, 9, 2, 2), 4)]);
            assert_eq!(verdict(&mask), REAL, "{mode:?}, a leaf after that");
        }
    }
}
