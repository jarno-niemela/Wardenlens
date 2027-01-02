//! A part of the picture that the user does not watch, such as a road: what moves in it is hidden
//! whatever it is, and everything else is judged as if it had not moved (ADR 0017 section 4).
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use proptest::prelude::*;

use super::super::areas::AreaMark::{Added, NotWatched};
use super::super::areas::{AreaMark, AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::scenes::{Clip, QUIET, area, clip, mask_from};
use super::super::scene::{block, union};
use super::stage::*;
use super::*;
use crate::events::FilterReason;

const HIDDEN: Verdict = Verdict::Filtered(FilterReason::NotWatched);

fn edit(mask: &mut MotionMask, marks: &[(AreaMark, CellSet)]) {
    let marks = marks.iter().flat_map(|(mark, cells)| {
        let places = cells
            .iter()
            .map(|c| (*mark, c.column().into(), c.row().into()));
        places.collect::<Vec<_>>()
    });
    mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
}

/// Rows 14 to 19, from edge to edge.
fn road() -> CellSet {
    block(0, 14, 32, 6)
}

/// A camera that has learned a plant in columns 4 to 9, rows 9 to 13, and does not watch the road.
fn mask() -> MotionMask {
    let mut mask = plant_mask();
    edit(&mut mask, &[(NotWatched, road())]);
    mask
}

/// From left to right, `speed` cells in a frame.
fn car(speed: f64, width: i32, top: f64, height: i32) -> Clip {
    clip(40, |k| {
        area(speed * k - f64::from(width), top, width, height)
    })
}

fn with(frames: &[CellSet], more: impl Fn(f64) -> CellSet) -> Clip {
    let more = clip(frames.len(), more);
    frames
        .iter()
        .zip(&more)
        .map(|(a, b)| union(&[*a, *b]))
        .collect()
}

#[test]
fn whatever_stays_on_the_road_is_filtered_and_whoever_leaves_it_is_shown() {
    let passing = car(1.0, 6, 15.0, 4);
    let table: Vec<(&str, Clip, Verdict)> = vec![
        ("a car along it", passing.clone(), HIDDEN),
        ("a fast one, 4 frames", car(8.0, 6, 15.0, 4), HIDDEN),
        (
            "a bus of 144 cells, a wide change",
            car(2.0, 24, 14.0, 6),
            HIDDEN,
        ),
        (
            "a person on it, which is what the user accepts",
            clip(60, |k| area(5.0 + k / 4.0, 14.0, 2, 5)),
            HIDDEN,
        ),
        (
            "a car that turns into the yard",
            clip(40, |k| area(k / 2.0, (15.0 - k / 2.0).max(3.0), 6, 4)),
            REAL,
        ),
        (
            "a person beside it while a car passes",
            with(&passing, |k| area(12.0 + k / 4.0, 6.0, 2, 5)),
            REAL,
        ),
        (
            "a faint person beside it, 1 cell in 3 frames",
            with(&passing, |k| {
                if (10.0..13.0).contains(&k) {
                    area(20.0, 8.0, 1, 1)
                } else {
                    QUIET
                }
            }),
            NONE,
        ),
        (
            "3 cells beside it in one frame",
            with(&passing, |k| {
                if (20.0..21.0).contains(&k) {
                    area(20.0, 8.0, 3, 1)
                } else {
                    QUIET
                }
            }),
            NONE,
        ),
        (
            "the plant, and a car",
            with(&passing, |k| {
                area(5.0 + (k / 2.0).floor() % 2.0, 10.0, 3, 3)
            }),
            USUAL,
        ),
        ("nothing at all", vec![QUIET; 40], NONE),
    ];
    for mode in [Mode::Day, Mode::Infrared] {
        for (name, frames, expected) in &table {
            let mut stage = Stage::new(mask());
            stage.mode = mode;
            stage.play(&[QUIET; 40]);
            stage.open(1);
            stage.play(frames);
            stage.play(&[QUIET; 25]);
            stage.close(1);
            stage.play(&[QUIET; 3]);
            let is_unlearned = mode == Mode::Infrared && *expected == USUAL;
            let expected = if is_unlearned { REAL } else { *expected };
            assert_eq!(stage.verdict(1), expected, "{name}, {mode:?}");
        }
    }
    // Without the area each of them is shown.
    for (name, frames, expected) in table {
        let verdict = judged(&plant_mask(), &frames);
        assert!(
            expected == NONE || verdict == REAL || verdict == NONE,
            "{name}"
        );
    }
}

/// How wide the border has to be drawn. Light and shadow of a car reach beyond it.
#[test]
fn one_row_beyond_the_area_is_shown_and_a_few_single_cells_are_not() {
    let above = |cells: i32, frames: f64| {
        with(&car(1.0, 6, 14.0, 6), |k| {
            if (10.0..10.0 + frames).contains(&k) {
                area(k, 13.0, cells, 1)
            } else {
                QUIET
            }
        })
    };
    let wider = {
        let mut mask = plant_mask();
        edit(&mut mask, &[(NotWatched, block(0, 13, 32, 8))]);
        mask
    };
    for (cells, frames, expected) in [
        (1, 2.0, HIDDEN),
        (2, 2.0, HIDDEN),
        (1, 3.0, NONE),
        (2, 3.0, REAL),
        (6, 1.0, NONE),
        (6, 20.0, REAL),
    ] {
        let clip = above(cells, frames);
        assert_eq!(judged(&mask(), &clip), expected, "{cells} in {frames}");
        assert_eq!(judged(&wider, &clip), HIDDEN, "drawn one cell larger");
    }
}

#[test]
fn it_takes_2_cells_in_3_frames_where_nobody_watches() {
    let spot = |cells: u8| block(10, 16, cells, 1);
    for (name, frames, camera, both, high) in [
        ("2 frames", vec![spot(4); 2], NONE, NONE, NONE),
        ("3 frames", vec![spot(2); 3], HIDDEN, HIDDEN, HIDDEN),
        ("1 cell", vec![spot(1); 20], NONE, NONE, HIDDEN),
        (
            "another track each time",
            (0..9)
                .map(|k| {
                    if k % 4 == 0 {
                        block(3 * k, 15, 2, 2)
                    } else {
                        QUIET
                    }
                })
                .collect(),
            HIDDEN,
            HIDDEN,
            HIDDEN,
        ),
    ] {
        for (raised_by, expected) in [
            (CAMERA, camera),
            (BOTH, both),
            (analysis(Sensitivity::High), high),
            (analysis(Sensitivity::Low), camera),
        ] {
            let mut stage = Stage::ready(mask());
            let at = MonoMs::from_millis(stage.now);
            stage
                .judge
                .open(id(1), at_once(at), raised_by, &mut stage.out);
            stage.play(&frames);
            stage.play(&[QUIET; 25]);
            stage.close(1);
            stage.play(&[QUIET; 3]);
            assert_eq!(stage.verdict(1), expected, "{name}, {raised_by:?}");
        }
    }
}

/// What the video does not show is doubt here as everywhere.
#[test]
fn a_doubt_stays_one_although_only_the_road_moved() {
    let passing = block(10, 15, 6, 4);
    for (shot, finding) in [
        (Shot::WarmUp, Finding::MissingFrames),
        (Shot::LightStep, Finding::LightChange),
        (Shot::Settling(passing), Finding::LightChange),
    ] {
        let mut stage = Stage::ready(mask());
        stage.open(1);
        stage.play(&[passing; 5]);
        assert_eq!(stage.last(1), Some(Finding::NotWatched));
        stage.show(shot);
        assert_eq!(stage.last(1), Some(finding));
        assert_eq!(stage.verdict(1), NONE);
    }

    // Frames that settle are no evidence of anything.
    let mut stage = Stage::ready(mask());
    for _ in 0..9 {
        stage.show(Shot::Settling(passing));
    }
    stage.play(&[QUIET; 20]);
    stage.open(1);
    stage.play(&[passing; 2]);
    assert_eq!(stage.last(1), None);

    // Later than 10 s after the open nothing hides an event that still waits.
    let mut stage = Stage::ready(mask());
    stage.open(1);
    stage.play(&[QUIET; 51]);
    stage.play(&[passing; 9]);
    assert_eq!(stage.last(1), Some(Finding::NoEvidence));

    let mut off = Stage::ready(mask());
    let mut marks = Vec::new();
    for cell in road().iter() {
        marks.push((NotWatched, cell.column().into(), cell.row().into()));
    }
    let switch = AreasEdit::new(marks, FilterSwitch::Off).unwrap();
    off.mask.edit_areas(&switch);
    off.open(1);
    off.play(&[passing; 9]);
    assert_eq!(off.last(1), Some(Finding::FilterOff));
}

/// A learned mask of over a quarter of the picture filters nothing, this neither. But the cells
/// that are not watched are not part of that quarter.
#[test]
fn a_quarter_of_the_picture_is_counted_without_the_road() {
    let wide = block(1, 1, 30, 12); // with its border 14 rows
    let passing = vec![block(10, 16, 6, 3); 10];
    let of = |not_watched: CellSet| {
        let mut mask = MotionMask::new();
        let added = wide.difference(&not_watched);
        edit(&mut mask, &[(NotWatched, not_watched), (Added, added)]);
        mask
    };
    let too_large = of(road());
    assert_eq!(MaskUse::of(&too_large, Mode::Day), MaskUse::TooLarge);
    assert_eq!(judged(&too_large, &passing), NONE);
    let larger = of(block(0, 5, 32, 15));
    assert_eq!(larger.area(Mode::Day).len(), 5 * 32);
    assert_eq!(MaskUse::of(&larger, Mode::Day), MaskUse::Active);
    assert_eq!(judged(&larger, &passing), HIDDEN);

    let mut only_the_road = MotionMask::new();
    assert_eq!(MaskUse::of(&only_the_road, Mode::Day), MaskUse::Learning);
    edit(&mut only_the_road, &[(NotWatched, road())]);
    assert_eq!(MaskUse::of(&only_the_road, Mode::Day), MaskUse::Active);
    assert_eq!(judged(&only_the_road, &passing), HIDDEN);
}

/// What was learned on the road before is large. It excuses nobody beside it.
#[test]
fn a_cell_that_is_not_watched_does_not_make_somebody_beside_it_usual() {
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
    edit(&mut mask, &[(NotWatched, large)]);
    assert_eq!(judged(&mask, &person), REAL);
}

/// The user draws or takes away the area while an event is open. What was seen before counts for
/// the cells that were watched then.
#[test]
fn an_event_that_sees_the_cells_change_is_shown_and_the_next_one_is_judged() {
    let passing = [block(10, 15, 6, 4); 6];
    for marks in [&[][..], &[(NotWatched, block(0, 14, 32, 5))]] {
        let mut stage = Stage::ready(mask());
        stage.open(1);
        stage.play(&passing);
        assert_eq!(stage.verdict(1), HIDDEN);
        edit(&mut stage.mask, marks);
        stage.play(&[QUIET; 1]);
        assert_eq!(stage.last(1), Some(Finding::AreasChanged));
        assert_eq!(Finding::AreasChanged.as_str(), "areas_changed");
        stage.close(1);
        stage.play(&[QUIET; 30]);
        stage.open(2);
        stage.play(&passing);
        let expected = if marks.is_empty() { REAL } else { HIDDEN };
        assert_eq!(stage.verdict(2), expected);
    }
    // The same area again, with another switch or mark, is no change.
    let mut stage = Stage::ready(mask());
    stage.open(1);
    stage.play(&passing);
    edit(
        &mut stage.mask,
        &[(NotWatched, road()), (Added, block(20, 2, 1, 1))],
    );
    stage.play(&passing);
    assert_eq!(stage.verdict(1), HIDDEN);
}

/// Somebody stands at the border, half of him on the road. His track begins anew with the cells
/// that are left, and no frame before the change counts for him.
#[test]
fn no_track_goes_on_over_a_change_of_the_cells() {
    let mut stage = Stage::ready(plant_mask());
    stage.play(&[block(20, 12, 2, 4); 2]);
    edit(&mut stage.mask, &[(NotWatched, road())]);
    stage.open(1);
    stage.play(&[block(20, 12, 2, 4); 2]);
    assert_eq!(stage.last(1), Some(Finding::SeenOutside));
    stage.play(&[block(20, 12, 2, 4); 1]);
    assert_eq!(stage.last(1), Some(Finding::MovedOutside));
}

/// Complete evidence keeps its own reason when video is lost, for an open event and for one that
/// was judged to its end.
#[test]
fn lost_video_keeps_the_reason() {
    for is_closed in [false, true] {
        for (frames, finding) in [
            (block(10, 15, 6, 4), Finding::NotWatched),
            (plant(1)[0], Finding::UsualMotion),
        ] {
            let mut stage = Stage::ready(mask());
            let at = MonoMs::from_millis(stage.now);
            let raised_by = analysis(Sensitivity::High);
            stage
                .judge
                .open(id(1), at_once(at), raised_by, &mut stage.out);
            stage.play(&[frames; 30]);
            if is_closed {
                stage.close(1);
                stage.play(&[QUIET; 3]);
            }
            stage.out.clear();
            stage.judge.lose_video(&mut stage.out);
            let expected = Judgement {
                event: id(1),
                finding,
                is_complete: true,
            };
            assert_eq!(stage.out, [expected], "{is_closed}");
        }
    }
}

/// What the method that raises the events sees.
fn by_detector(cells: CellSet) -> Report<'static> {
    let frame = super::super::activity::ValidFrame::for_test(cells, false, &[], &[]);
    Report {
        frame: 0,
        mode: Mode::Day,
        is_plain: false,
        spread: 4_000,
        is_step_while_settling: false,
        is_repeat: false,
        ended: &[],
        activity: super::super::activity::Activity::Valid(frame),
    }
}

/// The method that raises the events sees a car on the road, and the average does not.
#[test]
fn what_only_the_detector_sees_on_the_road_is_no_doubt() {
    for (seen, expected) in [
        (block(10, 15, 6, 4), HIDDEN),
        (block(0, 14, 32, 6), HIDDEN),
        (block(20, 10, 4, 5), NONE),
        // 128 cells, but 64 of them on the road.
        (block(0, 12, 32, 4), NONE),
    ] {
        let mut stage = Stage::ready(mask());
        let at = MonoMs::from_millis(stage.now);
        stage.judge.open(id(1), at_once(at), BOTH, &mut stage.out);
        stage.play(&[block(10, 15, 6, 4); 5]);
        let report = by_detector(seen);
        let detector = Some((&report, Sensitivity::High));
        stage.show_with(Shot::Cells(QUIET), detector);
        assert_eq!(stage.verdict(1), expected, "{} cells", seen.len());
    }
}

/// An added area and the cells that are not watched.
struct Border<'a>(&'a CellSet, &'a CellSet);

impl Border<'_> {
    /// Whether one blob of a frame has cells in both. It spreads from the cells of one, one step at a time and however many
    /// cells there are.
    fn is_crossed(&self, cells: &CellSet) -> bool {
        let area = self.0.grown().difference(self.1);
        let mut reached = cells.intersection(self.1);
        for _ in 0..24 * 32 {
            reached = reached.grown().intersection(cells);
        }
        reached.count_in(&area) > 0
    }
}

/// More than 115 cells move, so the analyser gives no blobs. Who steps from the road into the plant is shown all the same.
#[test]
fn whoever_comes_from_the_road_is_shown_however_much_moves() {
    let of = |added: CellSet| {
        let mut mask = MotionMask::new();
        edit(&mut mask, &[(NotWatched, road()), (Added, added)]);
        mask
    };
    let plant_beside = of(block(8, 8, 12, 5));
    let hedge = of(block(0, 10, 32, 3)); // with its border rows 9 to 13
    let up_from = |from: f64, column: f64, last: f64| {
        move |k: f64| match k {
            k if k < from => QUIET,
            k => area(column, (14.0 - (k - from)).max(last), 2, 4),
        }
    };
    let bus = || car(2.0, 24, 14.0, 6);
    let one_thing = |k: f64| match k {
        10.0..14.0 => block(7, 11, 13, 9),
        _ => QUIET,
    };
    let mut verdicts = Vec::new();
    for (name, mask, frames, expected) in [
        (
            "one thing of 117 cells",
            &plant_beside,
            clip(40, one_thing),
            NONE,
        ),
        (
            "a person while a truck of 132 cells passes",
            &plant_beside,
            with(&car(2.0, 22, 14.0, 6), up_from(12.0, 10.0, 9.0)),
            NONE,
        ),
        (
            "a person out of a bus of 144 cells",
            &mask(),
            with(&bus(), up_from(12.0, 6.0, 10.0)),
            NONE,
        ),
        (
            "a bus that touches the hedge",
            &hedge,
            car(2.0, 24, 13.0, 6),
            NONE,
        ),
        ("one that does not", &hedge, bus(), HIDDEN),
        (
            "the plant beside a bus, with a row between them",
            &mask(),
            with(&bus(), |k| area(5.0 + (k / 2.0).floor() % 2.0, 10.0, 3, 3)),
            USUAL,
        ),
    ] {
        assert!(frames.iter().any(|cells| cells.len() > 115), "{name}");
        verdicts.push((name, judged(mask, &frames), expected));
    }
    let wrong: Vec<_> = verdicts.iter().filter(|(_, is, want)| is != want).collect();
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A frame in which one blob reaches from the road into the mask is doubt, for as long before the event as a way counts. Two blobs side by side are not,
/// and a mode in which nothing is learned has no mask to reach into.
#[test]
fn what_reaches_from_the_road_into_the_mask_is_doubt() {
    let car = block(10, 15, 6, 4);
    let over = block(6, 13, 1, 2); // one cell in each
    let apart = union(&[block(6, 12, 2, 1), block(6, 14, 2, 1)]);
    for (name, frame, day, infrared) in [
        ("over the border", over, NONE, HIDDEN),
        ("two things", apart, HIDDEN, HIDDEN),
        ("beside the mask", block(20, 13, 1, 2), HIDDEN, HIDDEN),
    ] {
        for (mode, expected) in [(Mode::Day, day), (Mode::Infrared, infrared)] {
            // 10 s before the look-back at least, and never over 15 s.
            for (before, is_seen) in [(0, true), (15, true), (64, true), (89, false)] {
                let mut stage = Stage::ready(mask());
                stage.mode = mode;
                stage.play(&[QUIET; 40]);
                stage.play(&[frame]);
                stage.play(&vec![QUIET; before]);
                stage.open(1);
                stage.play(&[car; 5]);
                let expected = if is_seen { expected } else { HIDDEN };
                assert_eq!(stage.verdict(1), expected, "{name}, {mode:?}, {before}");
                if expected == NONE {
                    assert_eq!(stage.last(1), Some(Finding::SeenOutside));
                }
            }
        }
    }
    // Without the area nothing is crossed: it is judged by its cells alone.
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&[over]);
    assert_eq!(stage.last(1), None);
}

/// The frames that hide an event begin 0.4 s before its start, for every kind of event.
#[test]
fn a_car_counts_from_the_start_of_the_event() {
    let car = block(10, 15, 6, 4);
    for raised_by in [CAMERA, analysis(Sensitivity::High)] {
        // The last of 2 frames before the start, and one in the event.
        for (late_ms, expected) in [(0, HIDDEN), (1, NONE)] {
            let mut stage = Stage::ready(mask());
            stage.play(&[car; 20]);
            let start = stage.now + late_ms;
            stage.judge.open(
                id(1),
                at_once(MonoMs::from_millis(start)),
                raised_by,
                &mut stage.out,
            );
            stage.play(&[car; 1]);
            stage.play(&[QUIET; 60]);
            assert_eq!(stage.verdict(1), expected, "{raised_by:?}, {late_ms} ms");
        }
    }
}

/// "Only where nobody watches" is not true any more once the plant moves too, however late.
#[test]
fn a_hidden_event_gets_the_other_reason_when_something_moves_in_the_mask() {
    for (wait, is_hidden_before) in [(0, true), (70, true), (70, false)] {
        let mut stage = Stage::ready(mask());
        stage.open(1);
        if is_hidden_before {
            stage.play(&[block(10, 15, 6, 4); 5]);
            assert_eq!(stage.last(1), Some(Finding::NotWatched));
        }
        stage.play(&vec![QUIET; wait]);
        stage.play(&plant(10));
        let expected = if is_hidden_before {
            Finding::UsualMotion
        } else {
            Finding::NoEvidence
        };
        assert_eq!(stage.last(1), Some(expected), "after {wait} frames");
        let said = stage.out.len();
        stage.play(&[block(10, 15, 6, 4); 5]);
        assert_eq!(stage.out.len(), said, "and keeps it");
    }
}

/// 70 cars of 2 to 24 cells. Ten of them reach a row over the road.
fn cars() -> Vec<Clip> {
    let mut all = Vec::new();
    for speed in [0.5, 1.0, 2.0, 4.0, 8.0] {
        for (width, top, height) in [
            (3, 16.0, 2),
            (6, 15.0, 4),
            (10, 15.0, 4),
            (6, 14.0, 4),
            (8, 13.0, 6),
            (16, 14.0, 6),
            (24, 14.0, 6),
        ] {
            for start in [0.0, 0.5] {
                all.push(clip(90, |k| {
                    area(speed * (k + start) - f64::from(width), top, width, height)
                }));
            }
        }
    }
    all
}

/// A hedge that ends `gap` rows above the road with its border.
fn hedge(gap: u8) -> MotionMask {
    let mut mask = MotionMask::new();
    let cells = block(8, 8 - gap, 12, 5);
    edit(&mut mask, &[(NotWatched, road()), (Added, cells)]);
    mask
}

/// How it moves, down to its border.
fn swaying(gap: u8) -> impl Fn(f64) -> CellSet {
    move |k: f64| {
        let row = f64::from(8 - gap) + 3.0;
        area(10.0 + (k / 2.0).floor() % 2.0, row, 3, 3)
    }
}

/// The price of remembering who came from the road: after how many of 70 cars the next wind in the hedge is shown, by the time
/// between them. With a free row only a car that reaches over the road counts.
#[test]
fn how_many_cars_make_the_next_wind_an_event_that_is_shown() {
    let shown = |gap: u8, hedge_moves: bool, wait: usize| {
        let mask = hedge(gap);
        let after = |car: &Clip| {
            let last = car.iter().rposition(|cells| !cells.is_empty()).unwrap();
            let car = &car[..=last];
            let mut stage = Stage::ready(mask.clone());
            if hedge_moves {
                stage.play(&with(car, swaying(gap)));
            } else {
                stage.play(car);
            }
            stage.play(&vec![QUIET; wait]);
            stage.open(1);
            stage.play(&clip(20, swaying(gap)));
            stage.close(1);
            stage.play(&[QUIET; 3]);
            stage.verdict(1).filter_reason().is_none()
        };
        cars().iter().filter(|car| after(car)).count()
    };
    let table = [0, 1].map(|gap| {
        [false, true].map(|hedge_moves| [20, 45, 90].map(|wait| shown(gap, hedge_moves, wait)))
    });
    // 4 s, 9 s and 18 s later. First a hedge that was at rest when the car came.
    let touching = [[40, 30, 0], [40, 38, 0]];
    let apart = [[10, 6, 0], [10, 10, 0]];
    assert_eq!(table, [touching, apart]);
}

/// Every way from the road into the mask that the cut hides, other than one blob over the border: somebody who moves about in
/// the plant at the end, and was on the road.
#[test]
fn whoever_comes_from_the_road_is_shown_however_he_gets_over_the_border() {
    let at = |row: u8, height: u8| block(6, row, 2, height);
    let quiet = |count: usize| vec![QUIET; count];
    let steps = |rows: &[CellSet]| rows.to_vec();
    let table = [
        (
            "in one step",
            steps(&[at(15, 3), at(14, 3), at(11, 3)]),
            true,
        ),
        (
            "unseen for 2 s at the border",
            [
                steps(&[at(15, 3), at(14, 3)]),
                quiet(10),
                steps(&[at(11, 3)]),
            ]
            .concat(),
            true,
        ),
        (
            "in two pieces, the gap between them is at the border",
            steps(&[
                union(&[at(14, 1), at(16, 2)]),
                union(&[at(13, 1), at(15, 2)]),
            ]),
            true,
        ),
        (
            "he stood there for 20 s, and only his edges move as he goes on",
            [
                steps(&[at(15, 4), at(14, 4)]),
                quiet(100),
                steps(&[
                    union(&[at(13, 1), at(17, 1)]),
                    union(&[at(12, 2), at(16, 2)]),
                    union(&[at(11, 3), at(15, 3)]),
                    union(&[at(10, 4), at(14, 4)]),
                ]),
            ]
            .concat(),
            true,
        ),
        // Nothing of him was ever seen in the row at the border, so these can be a car and the plant.
        (
            "behind a wall",
            steps(&[at(15, 3), at(15, 2), at(11, 3)]),
            false,
        ),
    ];
    for (name, way, is_shown) in table {
        let way: Vec<CellSet> = way;
        for is_before in [false, true] {
            let mut stage = Stage::ready(mask());
            if is_before {
                stage.play(&way);
                stage.play(&clip(16, |k| {
                    area(6.0 + (k / 3.0).floor() % 2.0, 10.0, 2, 3)
                }));
            }
            stage.open(1);
            if !is_before {
                stage.play(&way);
            }
            stage.play(&clip(30, |k| {
                area(6.0 + (k / 3.0).floor() % 2.0, 10.0, 2, 3)
            }));
            stage.close(1);
            stage.play(&[QUIET; 3]);
            let is = stage.verdict(1).filter_reason().is_none();
            assert_eq!(is, is_shown, "{name}, {is_before}: {:?}", stage.last(1));
        }
    }
}

/// In watched ground between the road and the plant one frame of him is not enough to be seen, but he is followed.
#[test]
fn a_step_on_the_ground_between_does_not_hide_him() {
    let mut mask = MotionMask::new();
    let plant = block(4, 6, 8, 5); // with its border rows 5 to 11
    edit(&mut mask, &[(NotWatched, road()), (Added, plant)]);
    let at = |row: u8, width: u8| block(6, row, width, 2);
    let moves = clip(30, |k| area(6.0 + (k / 3.0).floor() % 2.0, 9.0, 2, 3));
    for (way, is_shown) in [
        (vec![at(14, 2), block(6, 12, 1, 2), at(10, 2)], true),
        (vec![block(6, 12, 1, 2), at(10, 2)], false), // he was never on the road
    ] {
        let frames = [way, moves.clone()].concat();
        let is = judged(&mask, &frames).filter_reason().is_none();
        assert_eq!(is, is_shown, "{:?}", judged(&mask, &frames));
    }
}

/// What only the other method saw on the road is nothing to an event of the camera.
#[test]
fn a_trail_of_the_detector_counts_only_for_an_event_of_the_analysis() {
    for (raised_by, expected) in [(CAMERA, USUAL), (BOTH, NONE)] {
        let mut stage = Stage::ready(mask());
        let at = at_once(MonoMs::from_millis(stage.now));
        stage.judge.open(id(1), at, raised_by, &mut stage.out);
        let (on_road, calm) = (by_detector(block(6, 14, 2, 3)), by_detector(QUIET));
        for (k, report) in (0_u8..10).zip([&on_road, &calm].into_iter().chain([&calm; 8])) {
            let plant = Shot::Cells(block(5 + k / 2 % 2, 11, 3, 3));
            let shot = if k == 0 { Shot::Cells(QUIET) } else { plant };
            stage.show_with(shot, Some((report, Sensitivity::High)));
        }
        assert_eq!(stage.verdict(1), expected, "{raised_by:?}");
    }
}

/// Once the user watches the road again, a car that was there before makes no wind doubtful, for either method.
#[test]
fn a_trail_does_not_count_once_everything_is_watched() {
    for raised_by in [CAMERA, BOTH] {
        let mut stage = Stage::ready(mask());
        let calm = by_detector(QUIET);
        let detector = (raised_by == BOTH).then_some((&calm, Sensitivity::High));
        let car = by_detector(block(5, 14, 6, 4));
        let seen = detector.map(|(_, sensitivity)| (&car, sensitivity));
        stage.show_with(Shot::Cells(block(5, 14, 6, 4)), seen);
        edit(&mut stage.mask, &[]);
        for _ in 0..30 {
            stage.show_with(Shot::Cells(QUIET), detector);
        }
        let at = at_once(MonoMs::from_millis(stage.now));
        stage.judge.open(id(1), at, raised_by, &mut stage.out);
        for k in 0..10 {
            // Down to its border beside the road.
            stage.show_with(Shot::Cells(block(5 + k / 2 % 2, 11, 3, 3)), detector);
        }
        assert_eq!(stage.verdict(1), USUAL, "{raised_by:?}");
    }
}

/// One of the two methods sees him on the road and the other one in the plant. That is doubt about an event of the analysis.
#[test]
fn the_two_methods_see_him_together() {
    let (road, plant) = (block(6, 14, 2, 3), block(6, 11, 2, 3));
    let usual = clip(10, |k| area(5.0 + (k / 2.0).floor() % 2.0, 10.0, 3, 3));
    for (raised_by, doubt) in [
        (analysis(Sensitivity::Medium), true),
        (BOTH, true),
        (CAMERA, false),
    ] {
        for (by_average, seen, is_doubt) in [
            (road, plant, true),
            (plant, road, true),
            (QUIET, road.union(&plant), true),
            (QUIET, road.union(&block(6, 11, 2, 2)), false), // a free row
            (QUIET, block(6, 13, 1, 2), true),
            (QUIET, block(2, 14, 24, 6).union(&plant), true), // 150 cells
        ] {
            let mut stage = Stage::ready(mask());
            let report = by_detector(seen);
            stage.show_with(
                Shot::Cells(by_average),
                Some((&report, Sensitivity::Medium)),
            );
            let at = at_once(MonoMs::from_millis(stage.now));
            stage.judge.open(id(1), at, raised_by, &mut stage.out);
            stage.play(&usual);
            let is = stage.last(1) == Some(Finding::OnlyDetector);
            assert_eq!(
                is,
                is_doubt && doubt,
                "{raised_by:?}, {seen:?}: {:?}",
                stage.last(1)
            );
        }
    }
    // What is too small for the sensitivity is nothing that the method calls motion.
    for (sensitivity, expected) in [(Sensitivity::Low, USUAL), (Sensitivity::Medium, NONE)] {
        let mut stage = Stage::ready(mask());
        let at = at_once(MonoMs::from_millis(stage.now));
        stage.judge.open(id(1), at, BOTH, &mut stage.out);
        let report = by_detector(block(6, 13, 1, 2));
        stage.show_with(Shot::Cells(QUIET), Some((&report, sensitivity)));
        stage.play(&usual);
        assert_eq!(stage.verdict(1), expected);
    }
}

/// What the two rules above cost: how many of 70 passing cars are shown, by where the hedge ends and how late the camera reports.
/// The ten that reach over the road are shown in any case.
#[test]
fn how_many_passing_cars_are_shown() {
    let shown = |mask: &MotionMask, late: usize, extra: &dyn Fn(f64) -> CellSet| {
        let mut count = 0;
        for frames in cars() {
            let frames = with(&frames, extra);
            let mut stage = Stage::ready(mask.clone());
            stage.play(&frames[..late]);
            stage.open(1);
            stage.play(&frames[late..]);
            stage.play(&[QUIET; 25]);
            stage.close(1);
            stage.play(&[QUIET; 3]);
            count += usize::from(stage.verdict(1).filter_reason().is_none());
        }
        count
    };
    let none = |_: f64| QUIET;
    let table: Vec<_> = [0, 1, 2]
        .map(|gap| {
            let mask = hedge(gap);
            [0, 5, 10].map(|late| [shown(&mask, late, &none), shown(&mask, late, &swaying(gap))])
        })
        .into();
    // For an event that opens as the car comes, 1 s later and 2 s later: with the hedge at rest, and while it sways. It hides a
    // car that is gone as usual motion.
    let apart = [[10, 10], [17, 10], [29, 10]];
    let touching = [[10, 40], [17, 40], [29, 40]];
    assert_eq!(table, [touching, apart, apart]);
}

/// One thing that moves for a while.
fn mover() -> impl Strategy<Value = (usize, usize, [u8; 4], [i8; 2])> {
    let size = prop_oneof![
        3 => (1_u8..9, 1_u8..8),
        1 => (16_u8..32, 5_u8..12), // mostly more cells than a frame with blobs has
    ];
    let size = (0_u8..30, 0_u8..22, size).prop_map(|(c, r, (w, h))| [c, r, w, h]);
    (0_usize..60, 1_usize..30, size, [-4_i8..5, -4_i8..5])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(192))]

    /// The judge with an area that is not watched and the judge that gets frames without these
    /// cells find the same. Only where the second one has nothing to hide an event by, the first
    /// one can hide it by what moved there. And what reaches from there into the mask is never hidden.
    #[test]
    fn what_is_watched_is_judged_as_if_nothing_else_had_moved(
        movers in proptest::collection::vec(mover(), 1..5),
        [left, top, width, height] in [0_u8..28, 0_u8..20, 1_u8..32, 1_u8..20],
        added in [0_u8..26, 0_u8..18, 1_u8..7, 1_u8..7],
        is_analysis: bool,
    ) {
        let cut = block(left, top, width.min(32 - left), height.min(24 - top));
        let [column, row, w, h] = added;
        let added = block(column, row, w, h).difference(&cut);
        let mut frames = vec![QUIET; 90];
        for (first, count, [column, row, w, h], [right, down]) in movers {
            for (k, frame) in (0_u32..).zip(frames.iter_mut().skip(first).take(count)) {
                let at = |from: u8, step: i8| f64::from(from) + f64::from(step) * f64::from(k) / 4.0;
                *frame = frame.union(&area(at(column, right), at(row, down), w.into(), h.into()));
            }
        }
        let raised_by = if is_analysis { analysis(Sensitivity::High) } else { CAMERA };
        let judge = |marks: &[(AreaMark, CellSet)], frames: &[CellSet]| {
            let mut mask = MotionMask::new();
            edit(&mut mask, marks);
            let mut stage = Stage::ready(mask);
            stage.play(&frames[..10]);
            let at = MonoMs::from_millis(stage.now);
            stage.judge.open(id(1), at_once(at), raised_by, &mut stage.out);
            stage.play(&frames[10..]);
            stage.close(1);
            stage.play(&[QUIET; 3]);
            stage.last(1).unwrap()
        };
        let whole = judge(&[(NotWatched, cut), (Added, added)], &frames);
        let without: Clip = frames.iter().map(|cells| cells.difference(&cut)).collect();
        let reference = judge(&[(Added, added)], &without);
        let border = Border(&added, &cut);
        let is_crossed = frames.iter().any(|cells| border.is_crossed(cells));
        prop_assert!(!is_crossed || whole.verdict().filter_reason().is_none(), "{whole:?}");
        if reference == Finding::NoEvidence && whole.verdict() == Verdict::None {
            // What moved on these cells may have hidden the event first. Then any later doubt shows it, where the other one still
            // waited for evidence until it was too late.
        } else if whole == Finding::SeenOutside && reference != whole {
            // Over the border in one frame, or first here and then there.
            let first = |set: &CellSet| frames.iter().position(|cells| cells.intersects(set));
            let last = |set: &CellSet| frames.iter().rposition(|cells| cells.intersects(set));
            let area = border.0.grown().difference(&cut);
            prop_assert!(first(&cut).is_some() && first(&cut) <= last(&area));
            prop_assert!(
                !matches!(reference, Finding::MovedOutside | Finding::MuchLarger | Finding::MissingFrames),
                "{reference:?}"
            );
        } else if whole == Finding::NotWatched {
            let moved = frames.iter().filter(|cells| cells.count_in(&cut) > 0).count();
            prop_assert!(moved >= 3);
            prop_assert!(matches!(reference, Finding::NoEvidence | Finding::UsualMotion), "{reference:?}");
        } else {
            prop_assert_eq!(whole, reference);
        }
    }

    /// The reference here is the whole picture: whoever reaches in one blob from the road into the mask is not hidden, for as
    /// long as a way counts. Something large fills the road in most of these, either method can be the one that sees it, and
    /// something small is now on the road and now in the mask beside it. Without the rule most would be usual motion.
    #[test]
    fn what_reaches_from_the_road_into_the_mask_is_never_hidden(
        vehicle in prop_oneof![Just(0_u8), 4_u8..32],
        [speed, started, column] in [0_u8..4, 0_u8..20, 6_u8..18],
        [width, height] in [1_u8..4, 2_u8..5],
        first in 0_usize..40,
        rows in proptest::collection::vec(9_u8..16, 1..12),
        each in 1_usize..5,
        opens in 0_usize..90,
        ready in 0_usize..25,
        (by_average, by_detector_too, raised) in (any::<bool>(), any::<bool>(), 0_usize..3),
    ) {
        let added = block(6, 8, 14, 5);
        let mut mask = MotionMask::new();
        edit(&mut mask, &[(NotWatched, road()), (Added, added)]);
        let steps: Vec<_> = rows.iter().flat_map(|row| vec![*row; each]).collect();
        let frames: Clip = (0_u32..90).zip(0_usize..)
            .map(|(k, at)| {
                let left = f64::from(speed) * f64::from(k) - f64::from(started);
                let vehicle = area(left, 14.0, vehicle.into(), 6);
                let small = at.checked_sub(first).and_then(|at| steps.get(at));
                let small = small.map_or(QUIET, |row| block(column, *row, width, height));
                union(&[vehicle, small])
            })
            .collect();
        let raised_by = [CAMERA, BOTH, analysis(Sensitivity::Medium)][raised];
        // The camera has no second method, so there the average sees it.
        let (average, detector) = match (by_average, by_detector_too) {
            _ if raised == 0 => (true, false),
            (false, false) => (false, true),
            both => both,
        };
        let plant = |k: usize| block(8 + u8::from(k % 4 > 1), 9, 3, 3);
        let mut stage = Stage::ready(mask);
        stage.play(&vec![QUIET; ready]);
        for k in 0..120 {
            if k == opens {
                let at = at_once(MonoMs::from_millis(stage.now));
                stage.judge.open(id(1), at, raised_by, &mut stage.out);
            }
            let moves = frames.get(k).copied().unwrap_or(QUIET);
            let usual = if k >= 90 { plant(k) } else { QUIET };
            let seen = by_detector(if detector { moves } else { QUIET });
            let shot = Shot::Cells(if average { moves.union(&usual) } else { usual });
            stage.show_with(shot, (raised > 0).then_some((&seen, Sensitivity::Medium)));
        }
        stage.close(1);
        stage.play(&[QUIET; 3]);
        // The look-back of 15 frames, and 50 before it.
        let road = road();
        let border = Border(&added, &road);
        let mut counted = frames.iter().skip(opens.saturating_sub(65));
        let is_crossed = counted.any(|cells| border.is_crossed(cells));
        let verdict = stage.verdict(1);
        prop_assert!(!is_crossed || verdict.filter_reason().is_none(), "{verdict:?}");
    }
}
