//! Attacks on what a measured size in an added area hides (#830, round 2).

use super::super::areas::AreaMark::Added;
use super::super::areas::{AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::scenes::{
    Clip, area, clip, cloth, hits, live, mask_of, pass_blocks, windy,
};
use super::super::scene::{block, union};
use super::stage::*;
use super::*;

fn added(cells: CellSet) -> MotionMask {
    let marks = cells.iter();
    let marks = marks.map(|c| (Added, c.column().into(), c.row().into()));
    let mut mask = MotionMask::new();
    mask.edit_areas(&AreasEdit::new(marks.collect::<Vec<_>>(), FilterSwitch::On).unwrap());
    mask
}

/// What one slot measures counts at once, whoever it was, in an added area as in a learned
/// one. Somebody of 4x5 cells walks in and works on one spot until the end of the second
/// slot. If he pauses for 4 s after every 10 s, his second slot trains, and then the next
/// one who stays inside is hidden. Small cloth on the same cells brings the size down, and
/// so do 90 blocks in which nothing hits them (#917).
#[test]
fn somebody_who_worked_in_an_area_with_pauses_raises_its_usual_size_until_cloth_moves_there() {
    let place = block(8, 8, 4, 4);
    let next: Clip = clip(40, |k| area(8.0 + (k / 3.0).floor() % 2.0, 7.0, 4, 5));
    let work = |pause: f64| {
        hits(&clip(3000, |k| {
            if k > 100.0 && k % (50.0 + pause) >= 50.0 {
                return CellSet::default();
            }
            let sway = (k / 3.0).floor() % 2.0;
            area((26.0 - k / 4.0).max(8.0) + sway, 7.0, 4, 5)
        }))
    };
    let (without, with) = (work(0.0), work(20.0));
    for (name, start) in [("added", added(place)), ("learned", mask_of(&place, 8))] {
        assert_eq!(judged(&start, &next), REAL, "{name}: 20 cells, 8 are usual");
        let mut mask = start.clone();
        live(&mut mask, &without);
        assert_eq!(judged(&mask, &next), REAL, "{name}, without a pause");

        let mut mask = start.clone();
        live(&mut mask, &with[..1]);
        assert_eq!(judged(&mask, &next), REAL, "{name}, the slot with his way");
        live(&mut mask, &with[1..]);
        assert_eq!(judged(&mask, &next), USUAL, "{name}, the second slot");
        let mut quiet = mask.clone();
        pass_blocks(&mut quiet, 90);
        if name == "added" {
            assert_eq!(judged(&quiet, &next), USUAL, "{name}, 90 blocks");
        }
        pass_blocks(&mut quiet, 1);
        assert_eq!(judged(&quiet, &next), REAL, "{name}, after 90 blocks");
        let mut small = [[0; 32]; 24];
        for cell in block(7, 7, 6, 6).iter() {
            small[usize::from(cell.row())][usize::from(cell.column())] = 4;
        }
        live(&mut mask, &[small; 12]);
        assert_eq!(judged(&mask, &next), REAL, "{name}, after an hour of cloth");
    }
}

/// Every way in from outside into an area in which cloth was measured, and one in which a
/// large thing was.
#[test]
fn nobody_who_comes_from_outside_is_hidden_by_an_area_that_was_hit() {
    let place = block(8, 6, 10, 8);
    let mut cloth_there = added(place);
    live(&mut cloth_there, &hits(&windy(9.0)));
    let mut large_there = added(place);
    let mut large = [[0; 32]; 24];
    for cell in block(10, 8, 5, 4).iter() {
        large[usize::from(cell.row())][usize::from(cell.column())] = 24;
    }
    live(&mut large_there, &[large]);
    for (name, mask) in [("cloth", cloth_there), ("large", large_there)] {
        for (width, height) in [(1, 3), (2, 5), (3, 6)] {
            for speed in [0.2, 0.5, 1.5] {
                for (dc, dr) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (0.7, 0.7)] {
                    let way = |k: f64| (12.0 - speed * k).max(0.0);
                    let walk: Clip = clip(70, |k| {
                        area(12.0 - dc * way(k), 8.0 - dr * way(k), width, height)
                    });
                    let pairs = walk.iter().zip(cloth(9.0, walk.len()));
                    let both: Clip = pairs.map(|(a, b)| union(&[*a, b])).collect();
                    for scene in [walk, both] {
                        let text = format!("{name} {width}x{height} {speed} {dc},{dr}");
                        assert_ne!(judged(&mask, &scene), USUAL, "{text}");
                    }
                }
            }
        }
    }
}
