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
        let report = Report {
            frame: 0,
            mode: Mode::Day,
            is_plain: false,
            spread: 4_000,
            is_step_while_settling: false,
            is_repeat: false,
            ended: &[],
            activity: super::super::activity::Activity::Valid(
                super::super::activity::ValidFrame::for_test(seen, false, &[], &[]),
            ),
        };
        let detector = Some((&report, Sensitivity::High));
        stage.show_with(Shot::Cells(QUIET), detector);
        assert_eq!(stage.verdict(1), expected, "{} cells", seen.len());
    }
}

/// An added area and the cells that are not watched.
struct Border<'a>(&'a CellSet, &'a CellSet);

impl Border<'_> {
    /// Whether a frame has cells in both, without which no blob can reach from one into the other.
    fn can_cross(&self, cells: &CellSet) -> bool {
        let area = self.0.grown().difference(self.1);
        cells.count_in(&area) > 0 && cells.count_in(self.1) > 0
    }
}

/// A frame in which one blob reaches from the road into the mask is doubt, in the look-back too. Two blobs side by side are not,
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
            for (before, is_seen) in [(0, true), (14, true), (15, false)] {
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

/// What the two rules above cost: how many of 60 passing cars are shown, by where the hedge ends and how late the camera reports.
/// Ten of them reach a row over the road, so they are shown in any case.
#[test]
fn how_many_passing_cars_are_shown() {
    let hedge = |gap: u8| {
        let mut mask = MotionMask::new();
        let cells = block(8, 8 - gap, 12, 5); // with its border it ends `gap` rows above the road
        edit(&mut mask, &[(NotWatched, road()), (Added, cells)]);
        mask
    };
    let swaying = |gap: u8| {
        move |k: f64| {
            let row = f64::from(8 - gap) + 3.0; // down to its border
            area(10.0 + (k / 2.0).floor() % 2.0, row, 3, 3)
        }
    };
    let shown = |mask: &MotionMask, late: usize, extra: &dyn Fn(f64) -> CellSet| {
        let mut count = 0;
        for speed in [0.5, 1.0, 2.0, 4.0, 8.0] {
            for (width, top, height) in [
                (3, 16.0, 2),
                (6, 15.0, 4),
                (10, 15.0, 4),
                (6, 14.0, 4),
                (8, 13.0, 6),
                (16, 14.0, 6),
            ] {
                for start in [0.0, 0.5] {
                    let frames = clip(90, |k| {
                        area(speed * (k + start) - f64::from(width), top, width, height)
                    });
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
            }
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
    let apart = [[10, 10], [17, 10], [27, 10]];
    let touching = [[10, 30], [17, 30], [27, 30]];
    assert_eq!(table, [touching, apart, apart]);
}

/// One thing that moves for a while.
fn mover() -> impl Strategy<Value = (usize, usize, [u8; 4], [i8; 2])> {
    let size = (0_u8..30, 0_u8..22, 1_u8..9, 1_u8..8).prop_map(|(c, r, w, h)| [c, r, w, h]);
    (0_usize..60, 1_usize..30, size, [-4_i8..5, -4_i8..5])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(192))]

    /// The judge with an area that is not watched and the judge that gets frames without these
    /// cells find the same. Only where the second one has nothing to hide an event by, the first
    /// one can hide it by what moved there.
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
        let e = Border(&added, &cut);
        if whole == Finding::SeenOutside && reference != whole {
            prop_assert!(frames.iter().any(|cells| e.can_cross(cells)));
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
}
