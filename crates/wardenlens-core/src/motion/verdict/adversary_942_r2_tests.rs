//! Attacks on round 2 of the cells that are not watched (#942): who crosses from them into a place with usual motion where the
//! judge does not see the crossing.

use super::super::activity::{Activity, Report, ValidFrame};
use super::super::areas::{AreaMark, AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::scenes::{Clip, QUIET, area, clip};
use super::super::scene::{block, union};
use super::super::track::is_wide_change;
use super::stage::*;
use super::*;

/// The plant in columns 4 to 9, rows 9 to 13, right beside the road in rows 14 to 19.
fn mask() -> MotionMask {
    let mut mask = plant_mask();
    let road = block(0, 14, 32, 6);
    let marks = road
        .iter()
        .map(|c| (AreaMark::NotWatched, c.column().into(), c.row().into()));
    mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
    mask
}

fn is_shown(verdict: Verdict) -> bool {
    matches!(verdict, Verdict::Real | Verdict::None)
}

/// A bus covers the road, so more than 15 % of the picture moves. In just these frames somebody steps from the road to the plant,
/// and stays there when the bus is gone.
#[test]
fn who_leaves_the_road_while_a_bus_passes_is_shown() {
    let frames: Clip = clip(70, |k| {
        let bus = area(2.0 * k - 24.0, 14.0, 24, 6);
        let row = (14.0 - (k - 10.0).max(0.0) / 2.0).max(10.0);
        union(&[bus, area(6.0, row, 2, 4)])
    });
    let crosses = |cells: &CellSet| cells.count_in(&block(6, 9, 2, 5)) > 0;
    let first = frames.iter().position(crosses).unwrap();
    assert!(
        is_wide_change(&frames[first]),
        "the bus is there when he leaves the road"
    );
    assert_eq!(frames.last().unwrap().count_in(&block(4, 9, 6, 5)), 8);
    assert!(is_shown(judged(&plant_mask(), &frames)), "without the area");
    let verdict = judged(&mask(), &frames);
    assert!(is_shown(verdict), "{verdict:?}");
}

/// He has come from the road a few seconds before the camera reports him, and moves about at the plant since then. His way counts
/// for 10 s, so that he is shown as if the road were watched.
#[test]
fn who_came_from_the_road_some_seconds_before_the_event_is_shown() {
    for (name, mask) in [("without the area", plant_mask()), ("with it", mask())] {
        let mut stage = Stage::ready(mask);
        stage.play(&clip(40, |k| {
            let column = (16.0 - k / 2.0).max(6.0);
            area(column, (15.0 - (k - 20.0).max(0.0) / 2.0).max(10.0), 2, 4)
        }));
        let moves = |count| clip(count, |k| area(6.0 + (k / 3.0).floor() % 2.0, 10.0, 2, 4));
        stage.play(&moves(12));
        stage.open(1);
        stage.play(&moves(30));
        stage.close(1);
        stage.play(&[QUIET; 3]);
        assert!(is_shown(stage.verdict(1)), "{name}: {:?}", stage.last(1));
    }
}

/// The method that raises the events sees somebody reach from the road to the plant, and the average sees only the plant.
#[test]
fn who_is_seen_crossing_only_by_the_detector_is_shown() {
    for (name, mask) in [("without the area", plant_mask()), ("with it", mask())] {
        let mut stage = Stage::ready(mask);
        let at = at_once(MonoMs::from_millis(stage.now));
        let raised_by = analysis(Sensitivity::Medium);
        stage.judge.open(id(1), at, raised_by, &mut stage.out);
        stage.play(&plant(10));
        let person = ValidFrame::for_test(block(6, 11, 2, 6), false, &[], &[]);
        let report = Report {
            frame: 0,
            mode: Mode::Day,
            is_plain: false,
            spread: 4_000,
            is_step_while_settling: false,
            is_repeat: false,
            ended: &[],
            activity: Activity::Valid(person),
        };
        for cells in plant(10) {
            stage.show_with(Shot::Cells(cells), Some((&report, Sensitivity::Medium)));
        }
        stage.close(1);
        stage.play(&[QUIET; 3]);
        assert!(is_shown(stage.verdict(1)), "{name}: {:?}", stage.last(1));
    }
}
