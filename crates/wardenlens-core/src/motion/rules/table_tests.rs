//! Every row of the table in ADR 0019 section 3, and its limits from both sides.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, StepCause, ValidFrame};
use super::super::analyser::MotionAnalyser;
use super::super::frame::FrameTime;
use super::super::grid::CellSet;
use super::super::scene::{Picture, block, union};
use super::MotionSignal::{Active, Connected, Inactive, Lost};
use super::stage::{Picture as Shown, *};
use super::*;
use crate::events::EventSource;
use crate::time::UnixMs;

/// The signals of these frames. Frame `n` arrives at `200 n`, from 1 on.
fn signals(frames: &str) -> Vec<MotionSignal> {
    let mut stage = Stage::new();
    stage.show(frames);
    stage.out
}

fn frame(number: u64) -> Arrival {
    at(number * FRAME_MS)
}

// ------------------------------------------------------------- start and end

#[test]
fn an_event_starts_when_3_of_5_frames_move_and_from_the_first_of_them() {
    for (frames, start) in [
        ("mmm", Some(1)),
        ("mm", None),
        ("m.m.m", Some(1)),
        ("mm..m", Some(1)),
        ("m..mm", Some(1)),
        ("m.m..m", None),
        ("m..m.m", None),
        ("mm...m", None),
        ("m.....m.m.m", Some(7)),
        ("..mmm", Some(3)),
        ("m...mmm", Some(5)),
    ] {
        let expected: Vec<_> = start.map(|n| Active(frame(n))).into_iter().collect();
        assert_eq!(signals(frames), expected, "{frames}");
    }
}

#[test]
fn an_event_ends_after_10_quiet_frames_and_at_the_last_moving_one() {
    for (frames, end) in [
        ("mmm.........", None),
        ("mmm..........", Some(3)),
        ("mmm.........m.........", None),
        ("mmm.........m..........", Some(13)),
        // Blind frames and a light step do not count, but do not break it either.
        ("mmm.....b.....", Some(3)),
        ("mmm.....b....", None),
        ("mmm.....s.....", Some(3)),
        ("mmm.....s....", None),
    ] {
        let expected: Vec<_> = [Active(frame(1))]
            .into_iter()
            .chain(end.map(|n| Inactive(frame(n))))
            .collect();
        assert_eq!(signals(frames), expected, "{frames}");
    }
}

// ---------------------------------------------------------- what moves

/// Whether a frame with these cells is a moving one.
fn moves(cells: CellSet, sensitivity: Sensitivity) -> bool {
    let mut rules = Stage::new().rules;
    let mut out = Vec::new();
    for number in 0..3 {
        let report = clear(Shot::Cells(cells)).report(number);
        rules.observe(&report, frame(number), sensitivity, &mut out);
    }
    !out.is_empty()
}

#[test]
fn a_blob_moves_from_4_2_or_1_cells_on() {
    for (sensitivity, least) in [
        (Sensitivity::Low, 4),
        (Sensitivity::Medium, 2),
        (Sensitivity::High, 1),
    ] {
        for cells in 0..6 {
            let blob = block(3, 3, cells, 1);
            assert_eq!(moves(blob, sensitivity), cells >= least, "{cells}");
        }
    }
    assert_eq!(Sensitivity::default(), Sensitivity::Medium);
}

#[test]
fn cells_with_one_empty_cell_between_them_are_one_blob() {
    let pair = |gap: u8| union(&[block(5, 5, 1, 1), block(6 + gap, 5, 1, 1)]);
    let sloped = |gap: u8| union(&[block(5, 5, 1, 1), block(6 + gap, 6 + gap, 1, 1)]);
    for gap in 0..4 {
        assert_eq!(moves(pair(gap), Sensitivity::Medium), gap <= 1, "{gap}");
        assert_eq!(moves(sloped(gap), Sensitivity::Medium), gap <= 1, "{gap}");
    }
    // A chain of four, and the largest blob counts, not the first.
    let chain: CellSet = (0..4)
        .flat_map(|n| block(4 * n, 3, 1, 1).iter().collect::<Vec<_>>())
        .collect();
    assert!(!moves(chain, Sensitivity::Low));
    let chain = union(&[0, 2, 4, 6].map(|x| block(x, 3, 1, 1)));
    assert!(moves(chain, Sensitivity::Low));
    assert!(moves(
        union(&[block(0, 0, 1, 1), block(9, 9, 2, 2)]),
        Sensitivity::Low
    ));
}

/// Lone cells, so that no blob is large enough: only their number can count.
#[test]
fn a_wide_change_is_movement() {
    let lone = |count: usize| -> CellSet {
        let all = (0..24).step_by(3).flat_map(|row| {
            (0..32)
                .step_by(3)
                .map(move |column| block(column, row, 1, 1))
        });
        let mut cells: Vec<_> = all.collect();
        cells.truncate(count);
        union(&cells)
    };
    assert!(!moves(lone(88), Sensitivity::Medium));
    let wide = |cells: u8| union(&[block(0, 0, 32, 3), block(0, 3, cells, 1)]);
    // 115 cells are a blob, 116 a wide change; both move.
    for cells in [19, 20] {
        assert!(moves(wide(cells), Sensitivity::Low));
        let frame = ValidFrame::for_test(wide(cells), false, &[], &[]);
        let blobs = moving_blobs(&frame, Sensitivity::Low).count();
        assert_eq!(blobs, usize::from(cells == 19));
    }
}

#[test]
fn the_sensitivity_can_change_with_any_frame() {
    let (mut rules, mut out) = (Stage::new().rules, Vec::new());
    let one_cell = clear(Shot::Cells(block(3, 3, 1, 1)));
    let play = [
        Sensitivity::High,
        Sensitivity::High,
        Sensitivity::Medium,
        Sensitivity::High,
    ];
    for (number, sensitivity) in (0..).zip(play) {
        assert_eq!(out, []);
        let report = one_cell.report(number);
        rules.observe(&report, frame(number), sensitivity, &mut out);
    }
    assert_eq!(out, [Active(frame(0))]);
}

// --------------------------------------------------------------- light

#[test]
fn a_light_step_clears_the_frames_and_a_further_one_moves() {
    for (frames, start) in [
        ("mmsm", None),
        ("mmsmmm", Some(4)), // who switched the lamp on
        ("s", None),
        ("s...f....", None), // on and off again
        ("sff", None),
        ("sfff", Some(2)),
        ("sf.f.f", Some(2)), // every 2 frames
        ("sf..f..f..f", None),
        ("sfmm", Some(2)),
        ("mmsf", None),
        ("mmf", Some(1)),
        ("ssss", None),
    ] {
        let expected: Vec<_> = start.map(|n| Active(frame(n))).into_iter().collect();
        assert_eq!(signals(frames), expected, "{frames}");
    }
}

#[test]
fn a_further_step_keeps_an_event_open_and_a_first_one_does_not() {
    assert_eq!(signals("mmm.........f.........").len(), 1);
    assert_eq!(signals("mmm.........s.").len(), 2);
}

/// Decided in #847: the cause of a step does not matter.
#[test]
fn a_mode_change_while_the_picture_settles_is_a_further_step() {
    for cause in [StepCause::Brightness, StepCause::ModeChange] {
        for settles in [false, true] {
            let mut report = clear(Shot::Step).report(0);
            let Activity::LightStep(step) = &mut report.activity else {
                panic!();
            };
            step.cause = cause;
            report.is_step_while_settling = settles;
            assert_eq!(is_further_step(&report), settles, "{cause:?}");
        }
    }
}

/// Something without colour right at the lens, there and away again: to the analyser
/// the camera switches to infrared and back, although nothing else changes.
#[test]
fn a_coat_that_takes_the_colour_away_again_and_again_starts_an_event() {
    let grey = Picture::wall();
    let pictures = [grey.clone().with_chroma(140), grey];
    for (frames_each, is_seen) in [(1, true), (2, true), (3, false)] {
        let (mut analyser, mut rules) = (MotionAnalyser::new(), Stage::new().rules);
        let mut out = Vec::new();
        for number in 0..41_u64 {
            let coat = number.max(26) - 26;
            let picture = &pictures[usize::try_from(coat.div_ceil(frames_each) % 2).unwrap()];
            let time = FrameTime {
                media: DurationMs::from_millis(number * FRAME_MS),
                arrival: MonoMs::from_millis(number * FRAME_MS),
            };
            let report = analyser.push(picture.frame(), time);
            rules.observe(&report, frame(number), Sensitivity::Low, &mut out);
        }
        assert_eq!(!out.is_empty(), is_seen, "{frames_each}");
    }
}

// ----------------------------------------------------------- lost video

#[test]
fn a_warm_up_ends_the_event_as_lost_and_never_as_inactive() {
    // The last frame that said something: a quiet one, a moving one; not the blind
    // one or the light step.
    for (frames, end) in [
        ("mmm..w", 5),
        ("mmmw", 3),
        ("mmm.bbw", 4),
        ("mmm.sw", 4),
        ("mmm.fw", 5),
    ] {
        assert_eq!(
            signals(frames),
            [Active(frame(1)), Lost(frame(end))],
            "{frames}"
        );
    }
    // Once, and then the first valid frame.
    let expected = [Active(frame(1)), Lost(frame(4)), Connected(frame(8))];
    assert_eq!(signals("mmm.www.."), expected);
    // Nothing of before counts for the next start.
    assert_eq!(signals("mmwm"), []);
    assert_eq!(signals("mmmwmm.m").last(), Some(&Active(frame(5))));
}

#[test]
fn a_loss_without_an_event_is_only_a_state() {
    let mut stage = Stage::new();
    assert_eq!(
        stage.rules.watch(),
        Watch::NotWatching(NotWatching::NoFrames)
    );
    for (frames, expected) in [
        ("w", Watch::WarmingUp),
        (".", Watch::Watching),
        ("w", Watch::WarmingUp),
        ("s", Watch::Watching),
    ] {
        stage.show(frames);
        assert_eq!(stage.rules.watch(), expected, "{frames}");
    }
    stage.wait(2_000);
    assert_eq!(
        stage.rules.watch(),
        Watch::NotWatching(NotWatching::NoFrames)
    );
    assert_eq!(stage.out, []);
}

#[test]
fn no_frame_for_2_s_is_lost_video() {
    let mut stage = Stage::new();
    stage.show("mmm.");
    stage.wait(1_999);
    assert_eq!((stage.out.len(), stage.rules.watch()), (1, Watch::Watching));
    stage.wait(1);
    assert_eq!(stage.out[1..], [Lost(frame(4))]);
    stage.wait(60_000);
    assert_eq!(stage.out.len(), 2, "once");
    // Before the first frame there is nothing to lose.
    let mut stage = Stage::new();
    stage.wait(60_000);
    assert_eq!(stage.out, []);
}

/// A reader that was too slow. Over more than 1 s the analyser does not see on either.
#[test]
fn reports_that_are_missing_for_over_1_s_are_lost_video() {
    let mut stage = Stage::new();
    stage.show("mmm.....");
    stage.miss(5); // 1.2 s from frame to frame
    stage.show(".");
    assert_eq!(stage.out, [Active(frame(1)), Lost(frame(8))]);
    stage.show(".");
    assert_eq!(stage.out[2..], [Connected(frame(15))]);
    stage.show("mm");
    stage.miss(5);
    stage.show("m");
    assert_eq!(stage.out.len(), 3);
    // The limit itself, for a movement and with one missing report.
    for (step, is_kept) in [(1_000, true), (1_001, false)] {
        let mut stage = Stage::new();
        stage.show("mm");
        stage.number += 1;
        stage.now += step - FRAME_MS;
        stage.show("m");
        assert_eq!(stage.is_open(), is_kept, "{step}");
    }
    // A number that comes again is another count, not a hole.
    let mut stage = Stage::new();
    stage.show("mm");
    stage.number = 0;
    stage.show("m");
    assert!(!stage.is_open());
}

/// Every way to lose reports of 12 frames, all with movement: the third one that is
/// heard starts the event, with the time of the first.
#[test]
fn no_pattern_of_lost_reports_drops_a_start() {
    for heard in 0..1_u32 << 12 {
        let mut stage = Stage::new();
        stage.show("....");
        let mut frames = vec![];
        for number in 5..17_u64 {
            if heard >> (number - 5) & 1 == 0 {
                stage.miss(1);
                continue;
            }
            stage.show("m");
            if frames.last().is_some_and(|last| number - last > 5) {
                frames.clear(); // lost video
            }
            frames.push(number);
            if frames.len() == 3 {
                break;
            }
        }
        let expected = match frames[..] {
            [first, _, _] => vec![Active(frame(first))],
            _ => vec![],
        };
        assert_eq!(stage.out, expected, "{heard:012b}");
    }
}

/// Nothing is known of the missing frames, so they are not among 10 quiet ones, but
/// they are among the 25 without an end in sight.
#[test]
fn a_hole_starts_the_quiet_frames_anew_and_is_no_sight_itself() {
    let mut stage = Stage::new();
    stage.show("mmm.........");
    stage.miss(1);
    stage.show(".........");
    assert_eq!(stage.take(), [Active(frame(1))]);
    stage.show(".");
    assert_eq!(stage.take(), [Inactive(frame(3))]);

    // Every second one is lost, so there are never two in a row.
    let mut stage = Stage::new();
    stage.show("mmm");
    for _ in 0..12 {
        stage.miss(1);
        stage.show(".");
    }
    assert_eq!(stage.take(), [Active(frame(1))]);
    stage.miss(1);
    stage.show(".");
    assert_eq!(
        stage.take(),
        [Lost(frame(29))],
        "26 frames, 13 of them heard"
    );

    // All frames of a hole count: 5 times 4 lost and 1 heard.
    let mut stage = Stage::new();
    stage.show("mmm");
    for _ in 0..5 {
        assert_eq!(stage.out, [Active(frame(1))]);
        stage.miss(4);
        stage.show(".");
    }
    assert_eq!(stage.take()[1..], [Lost(frame(28))]);

    // An end that waits stays what it is.
    let mut stage = Stage::new();
    stage.use_all_starts();
    stage.miss(1);
    stage.show(".");
    stage.wait(120_000);
    assert!(matches!(stage.take()[..], [Inactive(_)]));
}

/// While reports wait, the newest frame may be younger than it seems.
#[test]
fn a_tick_while_reports_wait_is_no_silence() {
    let mut stage = Stage::new();
    stage.show("mmm");
    let tick = |stage: &mut Stage, reports| {
        let now = at(stage.now + 60_000);
        stage.rules.tick(now, reports, &mut stage.out);
    };
    tick(&mut stage, Reports::Waiting);
    assert_eq!(stage.take(), [Active(frame(1))]);
    assert_eq!(stage.rules.watch(), Watch::Watching);
    tick(&mut stage, Reports::AllRead);
    assert_eq!(stage.take(), [Lost(frame(3))]);
    assert_eq!(
        stage.rules.watch(),
        Watch::NotWatching(NotWatching::NoFrames)
    );
}

/// Late frames of somebody who has stopped do not show his movement twice.
#[test]
fn a_still_frame_never_starts_an_event() {
    let mut stage = Stage::new();
    stage.show("mmm");
    let now = at(stage.now + 2_000);
    stage.rules.tick(now, Reports::AllRead, &mut stage.out);
    stage.show("..........");
    let expected = [Active(frame(1)), Lost(frame(3)), Connected(frame(4))];
    assert_eq!(stage.out, expected);
    // A moving one does, and it is the last moving one.
    let mut stage = Stage::new();
    stage.show("mmm");
    stage.rules.tick(now, Reports::AllRead, &mut stage.out);
    stage.take();
    stage.show(".m..........");
    let expected = [Connected(frame(4)), Active(frame(1)), Inactive(frame(5))];
    assert_eq!(stage.out, expected);
}

/// The 2 s count from the call, which is no earlier than the last tick.
#[test]
fn silence_counts_from_the_last_report_that_was_read() {
    let mut stage = Stage::new();
    stage.show("mm");
    let tick = |stage: &mut Stage, ms| {
        stage.rules.tick(at(ms), Reports::AllRead, &mut stage.out);
        stage.rules.watch()
    };
    let lost = Watch::NotWatching(NotWatching::NoFrames);
    assert_eq!(tick(&mut stage, 5_000), lost);
    stage.show("m"); // it arrived at 600 and is read after 5,000
    assert_eq!(tick(&mut stage, 6_999), Watch::Watching);
    assert_eq!(stage.take(), [Active(frame(1))]);
    assert_eq!(tick(&mut stage, 7_000), lost);
    assert_eq!(stage.take(), [Lost(frame(3))], "with the time of the frame");
}

/// With frames that are read late a loss is found later by as much. It closes the event
/// without the hold of the engine, for which the crash window has 60 s (ADR 0019
/// section 4), so there is room.
#[test]
fn a_late_reader_finds_the_loss_later_by_no_more_than_it_is_late() {
    for behind in [0, 1_900, 5_000, 20_000] {
        let mut stage = Stage::new();
        let now = at(behind);
        stage.rules.tick(now, Reports::AllRead, &mut stage.out);
        stage.show("mmm");
        let (seen, mut found) = (stage.now, None);
        for step in 1..200 {
            if step <= 24 {
                stage.show("b");
            } else {
                stage.now += FRAME_MS;
            }
            let now = stage.now + behind;
            if step % 5 == 0 {
                stage.rules.tick(at(now), Reports::AllRead, &mut stage.out);
            }
            if stage.out.len() > 1 {
                found = found.or(Some(now - seen));
            }
        }
        assert_eq!(stage.out, [Active(frame(1)), Lost(at(seen))], "{behind}");
        // 24 blind frames, 2 s, and up to one tick.
        let limit = 4_800 + 2_000 + 1_000 + behind;
        assert!(
            found.is_some_and(|found| found <= limit),
            "{behind}: {found:?}"
        );
    }
}

/// Late or lost is told by the frames themselves: how long after the last one they
/// arrived, not when they are read.
#[test]
fn a_tick_does_not_forget_the_frames() {
    for (step, starts) in [(FRAME_MS, true), (1_000, true), (1_001, false)] {
        let mut stage = Stage::new();
        stage.show("mm");
        let now = at(stage.now + 2_200);
        stage.rules.tick(now, Reports::AllRead, &mut stage.out);
        stage.now += step - FRAME_MS;
        stage.show("m");
        assert_eq!(stage.is_open(), starts, "{step}");
    }
}

/// The source may still be active from the rules before.
#[test]
fn the_first_signal_of_new_rules_is_a_lost() {
    let mut stage = Stage::fresh();
    stage.show("w.");
    assert_eq!(stage.out, [Lost(frame(1)), Connected(frame(2))]);
    let mut stage = Stage::fresh();
    stage.show("mmm");
    let expected = [Lost(frame(1)), Connected(frame(1)), Active(frame(1))];
    assert_eq!(stage.out, expected);
    // Also if no frame comes, whether or not reports wait.
    for reports in [Reports::AllRead, Reports::Waiting] {
        let mut stage = Stage::fresh();
        stage.rules.tick(at(7), reports, &mut stage.out);
        stage.rules.tick(at(9), reports, &mut stage.out);
        assert_eq!(stage.out, [Lost(at(7))]);
    }
}

/// Who holds the rules may think in the order of the signals.
#[test]
fn a_flashing_light_after_a_loss_connects_before_it_starts() {
    let expected = [
        Active(frame(1)),
        Lost(frame(3)),
        Connected(frame(6)),
        Active(frame(6)),
    ];
    assert_eq!(signals("mmmwsfff"), expected);
}

// ----------------------------------------------------- blind and frozen

const PLAIN: Watch = Watch::NotWatching(NotWatching::PicturePlain);
const FROZEN: Watch = Watch::NotWatching(NotWatching::PictureFrozen);

#[test]
fn a_picture_is_blind_after_25_frames_below_5_and_sees_again_from_6() {
    for shot in [STILL, moving()] {
        let mut stage = Stage::new();
        stage.play(with_spread(shot, 499), 24);
        assert_eq!(stage.rules.watch(), Watch::Watching);
        stage.see(with_spread(shot, 499));
        assert_eq!(stage.rules.watch(), PLAIN);
        stage.play(with_spread(shot, 599), 50);
        assert_eq!(stage.rules.watch(), PLAIN);
        stage.see(with_spread(shot, 600));
        assert_eq!(stage.rules.watch(), Watch::Watching);
        // Below 6 it stays as it is, and the frames count on.
        stage.play(with_spread(shot, 500), 50);
        assert_eq!(stage.rules.watch(), Watch::Watching);
        stage.play(with_spread(shot, 499), 24);
        stage.play(with_spread(shot, 599), 2);
        assert_eq!(stage.rules.watch(), Watch::Watching);
        stage.see(with_spread(shot, 499));
        assert_eq!(stage.rules.watch(), PLAIN);
    }
}

/// A lens that was covered before the camera came back is known at once.
#[test]
fn blind_frames_count_in_a_warm_up_and_a_lamp_ends_it() {
    let mut stage = Stage::new();
    stage.play(with_spread(Shot::WarmUp, 100), 25);
    assert_eq!(stage.rules.watch(), Watch::WarmingUp);
    stage.see(with_spread(STILL, 100));
    assert_eq!(stage.rules.watch(), PLAIN);
    stage.see(clear(Shot::Step));
    assert_eq!(stage.rules.watch(), Watch::Watching);
}

#[test]
fn a_blind_picture_still_starts_an_event() {
    let mut stage = Stage::new();
    stage.play(with_spread(STILL, 100), 40);
    stage.play(with_spread(moving(), 100), 3);
    assert_eq!(stage.out, [Active(frame(41))]);
}

/// Edge frames, between 5 and 6, are quiet only while the camera sees.
#[test]
fn a_still_frame_is_quiet_only_if_something_could_be_seen() {
    for (blind_before, spread, ends_as_calm) in [
        (0, 499, false),
        (0, 500, true),
        (25, 500, false),
        (25, 599, false),
        (25, 600, true),
    ] {
        let mut stage = Stage::new();
        stage.play(with_spread(moving(), 499), blind_before.max(3));
        stage.play(with_spread(STILL, spread), 25);
        let end = stage.out.pop();
        assert_eq!(matches!(end, Some(Inactive(_))), ends_as_calm, "{spread}");
        assert_eq!(matches!(end, Some(Lost(_))), !ends_as_calm, "{spread}");
    }
}

#[test]
fn an_event_without_an_end_in_sight_is_lost_after_25_still_frames() {
    let mut stage = Stage::new();
    // Nine quiet frames, the last of them the 14th.
    stage.show("mmmbbbbb.........bbbbbbbbbb");
    assert_eq!(stage.out.len(), 1, "24 still frames");
    stage.show("b");
    assert_eq!(stage.out[1..], [Lost(frame(17))]);
    // A moving one begins it anew.
    let mut stage = Stage::new();
    stage.show("mmm");
    stage.play(with_spread(STILL, 100), 24);
    stage.show("m");
    stage.play(with_spread(STILL, 100), 24);
    assert_eq!(stage.out.len(), 1);
    stage.show("b");
    assert_eq!(stage.out[1..], [Lost(frame(28))]);
}

#[test]
fn the_tenth_quiet_frame_wins_over_the_25th_still_one() {
    assert_eq!(
        signals("mmmbbbbbbbbbbbbbbb.........."),
        [Active(frame(1)), Inactive(frame(3))]
    );
}

#[test]
fn a_picture_is_frozen_when_300_in_a_row_are_equal() {
    let same = Shown {
        is_repeat: true,
        ..clear(STILL)
    };
    let mut stage = Stage::new();
    stage.see(clear(STILL));
    stage.play(same, 298);
    assert_eq!(stage.rules.watch(), Watch::Watching);
    stage.see(same);
    assert_eq!(stage.rules.watch(), FROZEN);
    stage.play(same, 500);
    assert_eq!(stage.rules.watch(), FROZEN);
    stage.see(clear(STILL));
    assert_eq!(stage.rules.watch(), Watch::Watching);
    // After a hole of up to 1 s it is still the same picture, but what was not seen
    // is not counted. After a longer one the count starts anew.
    for (missing, first) in [(4, 201), (5, 0)] {
        let mut stage = Stage::new();
        stage.see(clear(STILL));
        stage.play(same, 200);
        stage.miss(missing);
        stage.play(same, 299 - first);
        assert_eq!(stage.rules.watch(), Watch::Watching, "{missing}");
        stage.see(same);
        assert_eq!(stage.rules.watch(), FROZEN, "{missing}");
    }
    // A stuck stream is found although one report in ten is lost.
    let mut stage = Stage::new();
    for _ in 0..34 {
        stage.play(same, 9);
        stage.miss(1);
    }
    assert_eq!(stage.rules.watch(), FROZEN);
}

/// In the first 60 s it reads as calm, and later no event hangs open either.
#[test]
fn an_event_in_a_frozen_picture_ends_and_the_state_says_why_nothing_moves() {
    let mut stage = Stage::new();
    stage.show("mmm");
    let same = Shown {
        is_repeat: true,
        ..with_spread(STILL, 550)
    };
    stage.play(same, 299);
    assert_eq!(stage.out[1..], [Inactive(frame(3))]);
    assert_eq!(stage.rules.watch(), FROZEN);
}

#[test]
fn the_worst_cause_is_told_first() {
    let same = |shot| Shown {
        is_repeat: true,
        ..with_spread(shot, 100)
    };
    let mut stage = Stage::new();
    stage.play(same(STILL), 299);
    assert_eq!(stage.rules.watch(), PLAIN);
    stage.see(same(STILL));
    assert_eq!(stage.rules.watch(), FROZEN);
    stage.see(same(Shot::WarmUp));
    assert_eq!(stage.rules.watch(), Watch::WarmingUp);
    stage.wait(2_000);
    assert_eq!(
        stage.rules.watch(),
        Watch::NotWatching(NotWatching::NoFrames)
    );
}

// -------------------------------------------------------- limit per hour

#[test]
fn the_end_of_the_tenth_event_waits_for_the_next_start_and_keeps_its_time() {
    let mut stage = Stage::new();
    stage.show("mmm");
    let first = stage.now;
    for start in 2..=10 {
        stage.play(clear(STILL), 40); // past the hold
        assert!(!stage.is_open(), "{start}");
        stage.show("mmm");
    }
    let last = at(stage.now);
    stage.out.clear();
    // The first start came back 120 s after it was taken.
    while stage.now + FRAME_MS < first + 120_000 {
        stage.show(".");
        assert_eq!(stage.out, []);
    }
    assert!(stage.rules.is_limited());
    stage.show(".");
    assert_eq!(stage.out, [Inactive(last)]);
    assert!(!stage.rules.is_limited());
}

/// Ends that find a start, for starts at these times in seconds.
#[test]
fn one_start_comes_back_every_120_s_and_never_more_than_10() {
    let take = |bucket: &mut Bucket, times: usize, now: u64| {
        (0..times)
            .filter(|_| {
                let had = bucket.has_start(MonoMs::from_millis(now));
                bucket.take(MonoMs::from_millis(now));
                had
            })
            .count()
    };
    let mut bucket = Bucket::FULL;
    assert_eq!(take(&mut bucket, 30, 1_000_000), 10);
    assert_eq!(take(&mut bucket, 5, 1_119_999), 0);
    assert_eq!(take(&mut bucket, 5, 1_120_000), 1);
    // Looking does not cost the time that has passed.
    for now in (1_120_000..1_359_999).step_by(777) {
        bucket.has_start(MonoMs::from_millis(now));
    }
    assert_eq!(take(&mut bucket, 5, 1_359_999), 1);
    assert_eq!(take(&mut bucket, 5, 1_360_000), 1);
    assert_eq!(take(&mut bucket, 30, 90_000_000), 10);
    // A full bucket earns nothing: the next one is 120 s after the first start.
    let mut bucket = Bucket::FULL;
    assert!(bucket.has_start(MonoMs::from_millis(1_000_000)));
    assert_eq!(take(&mut bucket, 10, 1_100_000), 10);
    assert_eq!(take(&mut bucket, 1, 1_219_999), 0);
    assert_eq!(take(&mut bucket, 1, 1_220_000), 1);
}

#[test]
fn a_start_never_waits_even_with_none_left() {
    let mut stage = Stage::new();
    stage.use_all_starts();
    // The engine closes the event; the bucket stays empty.
    stage.follow(None);
    assert!(matches!(stage.take()[..], [Inactive(_)]));
    let from = stage.now + FRAME_MS;
    stage.show("mmm");
    assert_eq!(stage.out, [Active(at(from))]);
}

#[test]
fn movement_takes_a_waiting_end_back() {
    let mut calm = Stage::new();
    calm.use_all_starts();
    let mut lost = calm.clone();
    // One frame is enough after calm,
    calm.show("m");
    assert!(!calm.rules.is_limited() && calm.is_open());
    // after lost video it takes a start.
    lost.show("mw");
    assert!(lost.rules.is_limited());
    lost.show("mm...m");
    assert!(lost.rules.is_limited(), "3 of 6");
    lost.show("m");
    assert!(lost.rules.is_limited());
    lost.show("m");
    assert!(!lost.rules.is_limited() && lost.is_open());
    assert_eq!(
        (calm.take(), lost.take()),
        (vec![], vec![]),
        "the same event"
    );
}

#[test]
fn a_waiting_end_stays_what_it_was() {
    let mut stage = Stage::new();
    stage.use_all_starts();
    let calm = stage.rules.open.unwrap().last_moving;
    // Lost video later does not make calm a loss,
    stage.show("ww");
    stage.wait(120_000);
    assert_eq!(stage.take(), [Inactive(calm)]);
    // and calm later does not make a loss calm.
    let mut stage = Stage::new();
    stage.use_all_starts();
    stage.show("mw");
    let seen = at(stage.now - FRAME_MS);
    for _ in 0..600 {
        stage.show(".");
    }
    assert_eq!(stage.out[..1], [Lost(seen)]);
    assert_eq!(stage.out.len(), 2, "and connected: {:?}", stage.out);
}

/// The frames before an end that waited belong to the next movement.
#[test]
fn an_end_that_goes_out_leaves_the_frames_as_they_are() {
    let mut stage = Stage::new();
    stage.use_all_starts();
    stage.show("mw");
    for _ in 0..700 {
        let mut fork = stage.clone();
        fork.show("m");
        if !fork.is_open() {
            assert!(matches!(fork.out[..], [Lost(_)]), "with this very frame");
            let first = at(fork.now);
            fork.show("mm");
            assert_eq!(fork.out.last(), Some(&Active(first)));
            return;
        }
        stage.show(".");
    }
    panic!("the end never went out");
}

/// Starts in the hold of the engine do not cost anything, also at its last moment.
#[test]
fn a_start_in_the_hold_joins_and_costs_nothing() {
    // The end is sent with the 10th still frame, and the start with the third moving
    // one. 5 s are 25 frames.
    for (still, is_new) in [(10, false), (31, false), (32, true)] {
        let mut stage = Stage::new();
        for _ in 0..30 {
            stage.show("mmm");
            stage.play(clear(STILL), still);
        }
        assert_eq!(stage.rules.is_limited(), is_new, "{still}");
    }
}

/// How many starts are left.
fn starts(stage: &Stage) -> usize {
    let mut bucket = stage.rules.bucket.clone();
    let mut has_one = || {
        let had = bucket.has_start(stage.rules.now);
        bucket.take(stage.rules.now);
        had
    };
    (0..20).take_while(|_| has_one()).count()
}

/// `Lost` closes at once, so the next start is a new event even within the hold
/// of an earlier end.
#[test]
fn a_start_after_a_loss_always_counts() {
    let mut stage = Stage::new();
    stage.rules = MotionRules::new(DurationMs::from_secs(60));
    stage.show("mmm..........mmmw");
    assert_eq!(starts(&stage), 9, "the second start joined");
    stage.show("mmm");
    assert_eq!(starts(&stage), 8);
}

// ------------------------------------- the engine closed the event itself

#[test]
fn an_event_that_is_gone_is_released_and_started_again_after_3_frames() {
    let mut stage = Stage::new();
    stage.show("mmmmm");
    stage.follow(Some(7));
    stage.take();
    stage.follow(None);
    assert_eq!(stage.take(), [Inactive(frame(5))]);
    stage.follow(None);
    assert_eq!(stage.take(), [], "told twice");
    stage.show("mm");
    assert_eq!(stage.take(), []);
    stage.show("m");
    assert_eq!(stage.take(), [Active(frame(6))]);
    assert_eq!(starts(&stage), 8, "a new event, although within the hold");
}

#[test]
fn an_event_that_the_engine_replaced_is_ours() {
    let mut stage = Stage::new();
    stage.show("mmmmm");
    stage.follow(Some(7));
    stage.follow(Some(8));
    stage.follow(Some(8));
    stage.show("mmm");
    assert_eq!(stage.take(), [Active(frame(1))]);
    stage.show("..........");
    assert_eq!(stage.take(), [Inactive(frame(8))]);
}

/// Each new event costs a start, and only once.
#[test]
fn a_replaced_event_costs_a_start() {
    for (events, ends) in [(9, true), (10, false)] {
        let mut stage = Stage::new();
        stage.show("mmm");
        for id in 1..=events {
            stage.follow(Some(id));
            stage.follow(Some(id));
        }
        stage.show("..........");
        assert_eq!(!stage.is_open(), ends, "{events}");
    }
}

#[test]
fn a_waiting_end_goes_out_when_the_engine_closes_the_event() {
    let mut stage = Stage::new();
    stage.use_all_starts();
    let end = stage.rules.open.unwrap().last_moving;
    stage.follow(Some(10));
    let mut gone = stage.clone();
    assert_eq!(stage.take(), []);
    stage.follow(Some(11));
    gone.follow(None);
    assert_eq!(
        (stage.take(), gone.take()),
        (vec![Inactive(end)], vec![Inactive(end)])
    );
    assert!(!stage.is_open() && !gone.is_open());
    // A waiting `Lost` stays one. It releases the source too.
    let mut stage = Stage::new();
    stage.use_all_starts();
    stage.show("mw");
    let end = stage.now - FRAME_MS;
    stage.follow(None);
    assert_eq!(stage.take(), [Lost(at(end))]);
}

/// The camera opened an event of its own after the engine had closed ours: it is not
/// ours, so our source is released. Once the analysis has joined it, it is.
#[test]
fn an_event_of_the_camera_is_never_taken_for_ours() {
    let of = |source| EventSources::of(source);
    let theirs = [EventSource::Onvif, EventSource::Cgi].map(of);
    let event = |id, sources| (EventId::new(id).unwrap(), sources);
    let mut stage = Stage::new();
    stage.show("mmm");
    stage.follow(Some(1));
    let mut shared = stage.clone();
    let both = theirs[0].with(EventSource::Analysis);
    let open = [event(2, theirs[1]), event(1, both)];
    shared.rules.follow(open, &mut shared.out);
    assert_eq!(shared.take(), [Active(frame(1))], "joined by the camera");
    let open = theirs.map(|sources| event(2, sources));
    stage.rules.follow(open, &mut stage.out);
    assert_eq!(stage.take(), [Active(frame(1)), Inactive(frame(3))]);
}

/// The close of an event that our own end closed is no news, however late it is.
#[test]
fn a_late_close_does_not_touch_the_next_event() {
    let mut stage = Stage::new();
    stage.show("mmm");
    stage.follow(Some(1));
    stage.show("..........");
    stage.follow(None);
    assert_eq!(stage.take().len(), 2);
    stage.play(clear(STILL), 30);
    stage.show("mmm");
    // The message is about event 1, but the snapshot shows event 2.
    stage.follow(Some(2));
    assert_eq!(stage.take().len(), 1);
    assert!(stage.is_open());
}

// ------------------------------------------------------- clocks and numbers

/// A frame is analysed a little after it arrived, so its time can lie before that of
/// the last tick, and one that comes out of order before that of the last frame.
#[test]
fn a_time_that_goes_back_does_not_undo_what_has_passed() {
    let mut stage = Stage::new();
    stage.show("mmm..........");
    let end = stage.now;
    stage.wait(5_000); // the hold is over, and the video is lost
    stage.now = end + 4_000;
    stage.show("mmm");
    assert_eq!(starts(&stage), 8, "a new event, not the held one");

    let mut stage = Stage::new();
    stage.now = 10_000;
    stage.show("mmm");
    stage.now = 5_000;
    stage.show("m");
    stage.now = 10_700;
    stage.wait(0);
    assert_eq!(stage.out.len(), 1, "the newest frame is 100 ms old");
}

/// The same frames on a wall clock that jumps: only the stamps differ.
#[test]
fn a_wall_clock_that_jumps_changes_nothing_but_the_stamps() {
    let run = |jumps: bool| {
        let (mut rules, mut out) = (Stage::new().rules, Vec::new());
        for (number, frame) in (0..4_000).zip("mmmm...................w...bbbbb".chars().cycle()) {
            let picture = match frame {
                'm' => clear(moving()),
                'w' => clear(Shot::WarmUp),
                'b' => with_spread(STILL, 100),
                _ => clear(STILL),
            };
            let mut at = at(number * FRAME_MS);
            if jumps {
                let day = i64::try_from(number % 7).unwrap() * 86_400_000;
                at.wall = [
                    UnixMs::new(at.wall.as_i64() - day).unwrap(),
                    UnixMs::MIN,
                    UnixMs::MAX,
                ][usize::try_from(number % 3).unwrap()];
            }
            rules.observe(&picture.report(number), at, Sensitivity::Medium, &mut out);
        }
        let mono = |signal: &MotionSignal| match *signal {
            Active(at) => (0, at.mono),
            Inactive(at) => (1, at.mono),
            Lost(at) => (2, at.mono),
            Connected(at) => (3, at.mono),
        };
        out.iter().map(mono).collect::<Vec<_>>()
    };
    assert!(run(false).len() > 40);
    assert_eq!(run(false), run(true));
}

#[test]
fn the_rules_are_small_and_keep_no_picture() {
    assert!(size_of::<MotionRules>() < 1024);
}
