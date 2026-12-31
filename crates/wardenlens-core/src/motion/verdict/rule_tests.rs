//! The limits of each rule from both sides (ADR 0017 section 5).
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::grid::CellSet;
use super::super::mask::scenes::{Clip, QUIET, SEVEN_HOURS, area, hedge, hits, mask_from, mask_of};
use super::super::scene::{Dice, block, union};
use super::stage::*;
use super::*;

/// What a plant and `cells` cells outside give, for each number of frames the
/// cells are there, one after the other in the same place.
fn with_cells_outside(cells: i32, frames: usize) -> Verdict {
    let outside = |k| {
        if (20..20 + frames).contains(&k) {
            area(20.0, 5.0, cells, 1)
        } else {
            QUIET
        }
    };
    judged(&plant_mask(), &plant_and(60, outside))
}

#[test]
fn usual_motion_inside_the_mask_is_filtered() {
    assert_eq!(judged(&plant_mask(), &plant(60)), USUAL);
}

#[test]
fn cells_outside_are_doubt_or_real_from_their_limits_on() {
    let table = [
        (1, [USUAL, USUAL, NONE, NONE]),
        (2, [USUAL, USUAL, REAL, REAL]),
        (3, [NONE, NONE, REAL, REAL]),
    ];
    for (cells, expected) in table {
        for (frames, expected) in (1..).zip(expected) {
            let verdict = with_cells_outside(cells, frames);
            assert_eq!(verdict, expected, "{cells} cells in {frames} frames");
        }
    }
}

/// The plant moves for 200 frames; one cell outside, in another place each time.
fn seen_in(frames: &[usize]) -> Verdict {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant_and(200, |k| {
        let place = frames.iter().position(|frame| *frame == k);
        place.map_or(QUIET, |at| {
            block(14 + 3 * u8::try_from(at).unwrap(), 4, 1, 1)
        })
    }));
    stage.verdict(1)
}

#[test]
fn single_cells_outside_are_doubt_when_they_come_often_or_many_times() {
    assert_eq!(seen_in(&[10, 22, 34]), NONE, "3 in 25 frames");
    assert_eq!(seen_in(&[10, 22, 35]), USUAL, "3 in 26 frames");
    assert_eq!(seen_in(&[10, 40, 70, 100]), USUAL, "4 in all");
    assert_eq!(seen_in(&[10, 40, 70, 100, 130]), NONE, "5 in all");
}

/// Different things: no track has 3 frames.
#[test]
fn what_is_outside_is_real_only_when_one_track_shows_it() {
    let flies = |k| match k {
        20 => area(14.0, 4.0, 2, 1),
        21 => area(20.0, 4.0, 2, 1),
        22 => area(26.0, 4.0, 2, 1),
        _ => QUIET,
    };
    assert_eq!(judged(&plant_mask(), &plant_and(60, flies)), NONE);
}

/// Two parts of one track are added up in each frame.
#[test]
fn the_blobs_of_a_track_count_together() {
    let pair = |k| match k {
        20 => block(20, 5, 3, 1).iter().take(2).collect(),
        21..=23 => union(&[block(20, 5, 1, 1), block(22, 5, 1, 1)]),
        _ => QUIET,
    };
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant_and(23, pair));
    assert_eq!(stage.last(1), Some(Finding::MovedOutside));
}

/// Two things side by side, one after the other, and then one that touches both.
#[test]
fn a_joined_track_has_the_frames_of_both() {
    let outside = [block(20, 4, 1, 2), block(23, 4, 1, 2), block(21, 4, 2, 1)];
    let inside = [block(4, 10, 1, 2), block(7, 10, 1, 2), block(5, 10, 2, 1)];
    let larger = [block(10, 8, 2, 4), block(14, 8, 2, 4), block(12, 8, 2, 4)];
    let table = vec![
        (plant_mask(), outside, Finding::MovedOutside),
        (plant_mask(), inside, Finding::UsualMotion),
        (large_mask(1), larger, Finding::MuchLarger),
    ];
    for (mask, frames, expected) in table {
        let mut stage = Stage::ready(mask);
        stage.open(1);
        stage.play(&frames);
        assert_eq!(stage.last(1), Some(expected));
    }
}

/// One cell of the first and two of the second are 3 cells of one track.
#[test]
fn tracks_that_were_outside_together_before_they_joined_are_doubt() {
    let left = |outside: u8| block(4, 9 - outside, 1, 1 + outside);
    let right = |outside: u8| block(7, 9 - outside, 1, 1 + outside);
    let bridge = block(5, 9, 2, 1);
    let plant = block(8, 12, 2, 1);
    let run = |frames: &[CellSet]| {
        let mut stage = Stage::ready(plant_mask());
        stage.open(1);
        stage.play(frames);
        stage.last(1)
    };
    let mut frames = vec![union(&[left(0), right(0), plant]); 92];
    frames[91] = union(&[bridge, plant]);
    assert_eq!(run(&frames), Some(Finding::UsualMotion));
    frames[0] = union(&[left(1), right(2), plant]);
    // The left one is seen 3 times more, far enough apart to be no doubt.
    for later in [30, 60, 90] {
        frames[later] = union(&[left(1), right(0), plant]);
    }
    assert_eq!(run(&frames[..91]), Some(Finding::UsualMotion));
    assert_eq!(run(&frames), Some(Finding::SeenOutside));
    // A third one, older than both, takes them over one by one.
    let chain = [
        block(6, 11, 1, 2),
        union(&[left(1), right(2)]),
        block(5, 10, 1, 1),
        block(7, 10, 1, 1),
    ];
    assert_eq!(run(&chain[..3]), None);
    assert_eq!(run(&chain), Some(Finding::SeenOutside));
}

/// Learned are 10x8 cells, so the area has 120.
fn large_mask(usual: u8) -> MotionMask {
    mask_of(&block(10, 8, 10, 8), usual)
}

fn blob_of(cells: usize) -> CellSet {
    block(10, 8, 10, 8).iter().take(cells).collect()
}

#[test]
fn a_blob_is_much_larger_from_twice_and_6_cells_more_than_usual() {
    // max(2z, z + 6)
    for (usual, limit) in [(1, 7), (4, 10), (6, 12), (7, 14), (9, 18), (20, 40)] {
        let mask = large_mask(usual);
        let verdict = |cells| judged(&mask, &[blob_of(cells); 20]);
        assert_eq!(verdict(limit), USUAL, "{usual} usual, {limit} seen");
        assert_eq!(verdict(limit + 1), REAL, "{usual} usual, {limit} + 1 seen");
    }
}

#[test]
fn something_much_larger_is_real_from_3_frames_on() {
    let mask = large_mask(4);
    for (frames, expected) in [(1, USUAL), (2, USUAL), (3, REAL)] {
        let mut scene = vec![blob_of(5); 40];
        scene[20..20 + frames].fill(blob_of(40));
        assert_eq!(judged(&mask, &scene), expected, "{frames} frames");
    }
    let mut stage = Stage::ready(mask);
    stage.open(1);
    stage.play(&[blob_of(40); 3]);
    assert_eq!(stage.last(1), Some(Finding::MuchLarger));
}

/// A frame around the learned cells that touches them nowhere.
#[test]
fn a_blob_on_the_border_is_compared_with_the_learned_cells_beside_it() {
    let mask = mask_of(&block(4, 4, 3, 3), 4);
    let ring = union(&[
        block(3, 3, 5, 1),
        block(3, 7, 5, 1),
        block(3, 3, 1, 5),
        block(7, 3, 1, 5),
    ]);
    let mut stage = Stage::ready(mask);
    stage.open(1);
    stage.play(&[ring; 3]);
    assert_eq!(stage.last(1), Some(Finding::MuchLarger));
}

/// Of two learned places a blob covers, the one with the larger motion counts.
#[test]
fn the_largest_usual_size_that_a_blob_touches_counts() {
    let hits = |cells: &CellSet, size| {
        let of = |cell| if cells.contains(cell) { size } else { 0 };
        let mut hits = [[0; 32]; 24];
        for (cell, hit) in super::super::grid::Cell::all().zip(hits.as_flattened_mut()) {
            *hit = of(cell);
        }
        hits
    };
    let slots = [hits(&block(4, 4, 6, 4), 3), hits(&block(10, 4, 6, 4), 20)];
    let six = slots.map(|slot| [slot; 3]);
    let mask = mask_from(six.as_flattened(), &(0..35).collect::<Vec<_>>(), 6);
    assert_eq!(judged(&mask, &[block(4, 4, 5, 3); 20]), REAL, "15 of 3");
    assert_eq!(judged(&mask, &[block(5, 4, 5, 3); 20]), USUAL, "beside 20");
}

#[test]
fn usual_motion_needs_2_cells_in_3_frames_of_a_track() {
    let mask = plant_mask();
    let table = [(1, 10, NONE), (2, 2, NONE), (2, 3, USUAL), (3, 2, NONE)];
    for (cells, frames, expected) in table {
        let scene = vec![area(6.0, 10.0, cells, 1); frames];
        assert_eq!(judged(&mask, &scene), expected, "{cells} in {frames}");
    }
}

#[test]
fn nothing_visible_or_no_mask_is_never_filtered() {
    assert_eq!(judged(&plant_mask(), &[QUIET; 40]), NONE);
    assert_eq!(judged(&MotionMask::new(), &[QUIET; 40]), NONE);
    assert_eq!(judged(&MotionMask::new(), &plant(60)), REAL);
}

/// Every single frame that is doubt, with its name.
fn doubts() -> [(Shot, Finding); 5] {
    [
        (Shot::WarmUp, Finding::MissingFrames),
        (Shot::LightStep, Finding::LightChange),
        (Shot::Settling(QUIET), Finding::LightChange),
        (
            Shot::Cells(area(0.0, 0.0, 29, 4)),
            Finding::WideChange, // 116 cells
        ),
        (Shot::Cells(area(20.0, 5.0, 3, 1)), Finding::SeenOutside),
    ]
}

#[test]
fn one_doubtful_frame_ends_the_filtering_for_good() {
    for (shot, finding) in doubts() {
        let mut stage = Stage::ready(plant_mask());
        stage.open(1);
        stage.play(&plant(20));
        assert_eq!(stage.verdict(1), USUAL);
        stage.show(shot);
        assert_eq!(stage.last(1), Some(finding));
        stage.play(&plant(100));
        assert_eq!(stage.last(1), Some(finding), "it stays");
    }
}

#[test]
fn doubt_in_the_3_s_before_the_event_counts_and_before_that_it_does_not() {
    for (shot, finding) in doubts() {
        for (before, expected) in [(14, NONE), (15, USUAL)] {
            let mut stage = Stage::ready(plant_mask());
            stage.show(shot);
            stage.play(&plant(before));
            stage.open(1);
            assert_eq!(stage.verdict(1), expected, "{finding:?}, {before} later");
        }
    }
}

#[test]
fn a_wide_change_begins_above_115_cells() {
    let mask = mask_of(&block(4, 4, 10, 8), 9);
    let mut stage = Stage::ready(mask);
    stage.open(1);
    stage.play(&[block(4, 4, 3, 3); 5]);
    let wide = block(3, 3, 12, 10);
    stage.play(&[wide.iter().take(115).collect()]);
    assert_eq!(
        stage.verdict(1),
        USUAL,
        "much larger, but in one frame only"
    );
    stage.play(&[wide.iter().take(116).collect()]);
    assert_eq!(stage.last(1), Some(Finding::WideChange));
}

#[test]
fn a_report_that_was_left_out_is_doubt() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(10));
    stage.number += 1;
    stage.play(&plant(1));
    assert_eq!(stage.last(1), Some(Finding::MissingFrames));
}

/// Its tracks have the ids of other ones.
#[test]
fn a_new_analyser_is_doubt_and_its_tracks_are_new() {
    let mut stage = Stage::ready(MotionMask::new());
    stage.open(1);
    stage.play(&[area(20.0, 5.0, 2, 1); 2]);
    stage.renew_analyser();
    stage.play(&[area(3.0, 5.0, 2, 1)]);
    assert_eq!(stage.last(1), Some(Finding::MissingFrames), "not real");
}

/// Somebody under a lamp that toggles in every frame for 9 s, and one that
/// toggles in every second one (ADR 0019 section 4).
#[test]
fn a_person_under_a_flashing_lamp_is_not_hidden() {
    let person = |k: u8| Shot::Settling(area(5.0 + f64::from(k % 4), 10.0, 2, 3));
    let every: Vec<_> = (0..45).map(|_| Shot::LightStep).collect();
    let second = (0..45).map(|k| [Shot::LightStep, person(k)]);
    let second: Vec<_> = second.flatten().collect();
    for lamp in [every, second] {
        let mut scene: Vec<_> = plant(5).into_iter().map(Shot::Cells).collect();
        scene.extend(lamp);
        assert_eq!(judged_shots(&plant_mask(), &scene), NONE);
    }
}

/// After a light step the cells of 3 s may be the light, but who is still there
/// then is real.
#[test]
fn somebody_who_moves_on_after_a_light_step_is_real() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.show(Shot::LightStep);
    for _ in 0..15 {
        stage.show(Shot::Settling(area(20.0, 5.0, 2, 4)));
    }
    assert_eq!(stage.last(1), Some(Finding::LightChange));
    stage.play(&[area(20.0, 5.0, 2, 4); 2]);
    assert_eq!(stage.verdict(1), NONE);
    stage.play(&[area(20.0, 5.0, 2, 4)]);
    assert_eq!(stage.verdict(1), REAL);
}

/// 19x7 learned cells have an area of 189, and one in the corner has 4.
#[test]
fn a_mask_over_more_than_a_quarter_of_the_picture_filters_nothing() {
    let below = mask_of(&block(8, 8, 14, 10), 9);
    let above = mask_of(&union(&[block(8, 8, 19, 7), block(0, 0, 1, 1)]), 9);
    let motion: Clip = vec![block(10, 10, 3, 3); 20];
    assert_eq!(below.area(Mode::Day).len(), 192);
    assert_eq!(MaskUse::of(&below, Mode::Day), MaskUse::Active);
    assert_eq!(judged(&below, &motion), USUAL);
    assert_eq!(above.area(Mode::Day).len(), 193);
    assert_eq!(MaskUse::of(&above, Mode::Day), MaskUse::TooLarge);
    assert_eq!(judged(&above, &motion), NONE);

    let mut stage = Stage::ready(above.clone());
    stage.play(&motion);
    stage.open(1);
    assert_eq!(stage.last(1), Some(Finding::MaskTooLarge));
    let stored = MotionMask::from_bytes(&above.to_bytes()).unwrap();
    assert_eq!(MaskUse::of(&stored, Mode::Day), MaskUse::TooLarge);
}

#[test]
fn a_mask_that_grows_too_large_during_an_event_shows_it() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(10));
    assert_eq!(stage.verdict(1), USUAL);
    stage.mask = mask_of(&block(0, 0, 32, 24), 9);
    stage.play(&plant(1));
    assert_eq!(stage.last(1), Some(Finding::MaskTooLarge));
}

#[test]
fn each_mode_has_its_own_mask() {
    let mask = plant_mask();
    assert_eq!(MaskUse::of(&mask, Mode::Day), MaskUse::Active);
    assert_eq!(MaskUse::of(&mask, Mode::Infrared), MaskUse::Learning);
    let mut stage = Stage::new(mask);
    stage.mode = Mode::Infrared;
    stage.play(&[QUIET; 20]);
    stage.open(1);
    stage.play(&plant(20));
    assert_eq!(stage.verdict(1), REAL);
}

#[test]
fn every_finding_has_its_verdict_and_an_own_name() {
    let all = [
        (Finding::MovedOutside, REAL),
        (Finding::MuchLarger, REAL),
        (Finding::MissingFrames, NONE),
        (Finding::LightChange, NONE),
        (Finding::WideChange, NONE),
        (Finding::SeenOutside, NONE),
        (Finding::Travelled, NONE),
        (Finding::MaskNotKnown, NONE),
        (Finding::MaskTooLarge, NONE),
        (Finding::UsualMotion, USUAL),
        (Finding::NoEvidence, NONE),
    ];
    let names: std::collections::BTreeSet<_> = all.iter().map(|(f, _)| f.as_str()).collect();
    assert_eq!(names.len(), all.len());
    for (finding, verdict) in all {
        assert_eq!(finding.verdict(), verdict, "{finding:?}");
    }
}

/// Somebody of 2x3 cells inside a large area. 4 cells of way are the limit, as for
/// a track that never teaches the mask, across and down, for one track or two that
/// join, and also when most of the way was before the event.
#[test]
fn a_track_that_travels_4_cells_inside_the_mask_is_doubt() {
    let mask = mask_of(&block(4, 4, 14, 8), 6);
    let last = |before: &[CellSet], event: &[CellSet]| {
        let mut stage = Stage::ready(mask.clone());
        stage.play(before);
        stage.open(1);
        stage.play(event);
        stage.last(1)
    };
    let (usual, travelled) = (Some(Finding::UsualMotion), Some(Finding::Travelled));
    for (cells, expected) in [(3, usual), (4, travelled)] {
        let across: Clip = (0..=cells).map(|k| block(6 + k, 7, 2, 3)).collect();
        let back: Clip = (0..=cells).map(|k| block(12 - k, 7, 2, 3)).collect();
        let down: Clip = (0..=cells).map(|k| block(8, 6 + k, 2, 3)).collect();
        let joined = [
            union(&[block(6, 7, 1, 3), block(6 + cells, 7, 1, 3)]),
            union(&[block(6, 7, 1, 3), block(6 + cells, 7, 1, 3)]),
            block(6, 7, 1 + cells, 1),
        ];
        for way in [&across[..], &back, &down, &joined] {
            assert_eq!(last(&[], way), expected, "{cells}");
        }
        let (early, late) = across.split_at(across.len() - 1);
        let stays = [late[0]; 20];
        assert_eq!(last(early, &stays), expected, "{cells}, begun before");
    }
    // The centre moves 3.9 cells, from 6.5 to 10.4.
    let almost = [6, 7, 8].map(|column| block(column, 7, 2, 3));
    let almost = [
        &almost[..],
        &[union(&[block(10, 7, 1, 3), block(11, 7, 1, 2)])],
    ]
    .concat();
    assert_eq!(last(&[], &almost), usual);
    let gone: Clip = (0..=6).map(|k| block(6 + k, 7, 2, 3)).collect();
    let before = [&gone[..], &[QUIET; 20]].concat();
    assert_eq!(last(&before, &[block(8, 7, 2, 3); 4]), usual);
}

/// The rule against travelling costs nothing where branches move all over a hedge.
#[test]
fn a_learned_hedge_never_travels() {
    let mut dice = Dice::new(3);
    let slots: Vec<_> = (0..12)
        .flat_map(|_| hits(&hedge(&mut dice, 26, 7.0)))
        .collect();
    let mut stage = Stage::ready(mask_from(&slots, &SEVEN_HOURS, 12));
    let frames = hedge(&mut dice, 26, 7.0);
    let mut filtered = 0;
    for (event, part) in (1..).zip(frames.chunks(100)) {
        stage.open(event);
        stage.play(&part[..50]);
        stage.close(event);
        stage.play(&part[50..]);
        assert_ne!(stage.last(event), Some(Finding::Travelled));
        filtered += u32::from(stage.verdict(event) == USUAL);
    }
    assert!(filtered >= 5, "{filtered} of 15");
}

/// The frame counts as one with cells outside, whichever track comes first.
#[test]
fn a_cell_outside_counts_also_when_the_track_of_the_plant_comes_later() {
    for (row, name) in [(5, "above"), (17, "below")] {
        let frames = plant_and(3, |_| block(20, row, 1, 1));
        assert_eq!(judged(&plant_mask(), &frames), NONE, "{name}");
    }
}

/// A thing goes 4 cells and then stays, without a pause. The way counts while its
/// first frame is at most 50 frames old and never from 75 on, whenever it began.
#[test]
fn a_way_is_forgotten_after_10_to_15_s() {
    let mask = mask_of(&block(4, 4, 14, 8), 6);
    for (age, expected) in [(50, Finding::Travelled), (75, Finding::UsualMotion)] {
        for shift in 0..25 {
            let mut stage = Stage::ready(mask.clone());
            stage.play(&vec![QUIET; shift]);
            stage.play(&[6, 7, 8, 9].map(|column| block(column, 7, 2, 3)));
            // The first frame of the event is `age` frames after the first here.
            stage.play(&vec![block(10, 7, 2, 3); age + 15 - 4]);
            stage.open(1);
            stage.play(&[block(10, 7, 2, 3)]);
            assert_eq!(stage.last(1), Some(expected), "{age} {shift}");
        }
    }
}

/// A join does not make a way younger, nor lose it.
#[test]
fn the_way_of_a_joined_track_keeps_its_age() {
    let mask = mask_of(&block(4, 4, 14, 8), 6);
    let stays = block(8, 9, 2, 1);
    for (age, expected) in [(50, Finding::Travelled), (75, Finding::UsualMotion)] {
        for shift in 0..25 {
            for is_older in [false, true] {
                let mut stage = Stage::ready(mask.clone());
                stage.play(&vec![QUIET; shift]);
                if is_older {
                    stage.play(&[stays; 5]);
                }
                let way = [6, 7, 8, 9].map(|column| block(column, 5, 2, 2));
                let (gone, bridge) = (block(10, 5, 2, 2), block(8, 7, 2, 2));
                stage.play(&way.map(|cells| union(&[cells, stays])));
                stage.play(&vec![union(&[gone, stays]); age + 15 - 5]);
                stage.play(&[union(&[gone, bridge, stays])]);
                stage.open(1);
                stage.play(&[union(&[gone, stays])]);
                assert_eq!(stage.last(1), Some(expected), "{age} {shift} {is_older}");
            }
        }
    }
}

/// The plant never rests and what came near it is one track with it from then on.
/// No finding outlives its frames: an event that has none of them is filtered.
#[test]
fn nothing_that_joined_a_plant_that_never_rests_counts_in_later_events() {
    let table = [
        (block(9, 9, 3, 3), Finding::MovedOutside),
        (block(4, 9, 6, 4), Finding::MuchLarger),
        (block(10, 9, 2, 1), Finding::MovedOutside),
        (block(10, 9, 1, 1), Finding::SeenOutside),
    ];
    for (extra, expected) in table {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&plant(20));
        stage.play(&plant_and(6, |_| extra));
        stage.open(1);
        stage.play(&plant(5));
        assert_eq!(stage.last(1), Some(expected));
        stage.close(1);
        stage.play(&plant(10));
        stage.open(2);
        stage.play(&plant(5));
        let last = stage.last(2);
        assert_eq!(last, Some(Finding::UsualMotion), "after {expected:?}");
    }
}
