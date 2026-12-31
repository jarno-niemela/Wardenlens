//! Complete evidence when video is lost (ADR 0019 section 4): what the judge says then, what it makes of
//! the frames that come later, and the whole chain with the rules and the engine.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, ValidFrame};
use super::super::grid::CellSet;
use super::super::mask::scenes::QUIET;
use super::super::scene::{Dice, block, union};
use super::super::track::Tracker;
use super::Sensitivity::{High, Low, Medium};
use super::analysis_tests::{Chain, report, valid};
use super::stage::*;
use super::*;
use crate::events::{Change, EndReason};

const OURS: RaisedBy = analysis(Medium);

fn open(stage: &mut Stage, event: u64, raised_by: RaisedBy) {
    let times = at_once(MonoMs::from_millis(stage.now));
    stage
        .judge
        .open(id(event), times, raised_by, &mut stage.out);
}

/// An event of the analysis that opened `frames` frames ago; the plant has moved since.
fn filtered(frames: usize) -> Stage {
    let mut stage = Stage::ready(plant_mask());
    open(&mut stage, 1, OURS);
    stage.play(&plant(frames));
    assert_eq!(stage.verdict(1), USUAL);
    stage
}

/// Video is lost now: the events whose evidence is complete.
fn lose(stage: &mut Stage) -> Vec<u64> {
    let mut found = vec![];
    stage.judge.lose_video(&mut found);
    let told = found.iter().map(|judgement| {
        assert!(judgement.is_complete && judgement.verdict() == USUAL);
        judgement.event.get()
    });
    told.collect()
}

/// The same without a trace.
fn would_lose(stage: &Stage) -> Vec<u64> {
    lose(&mut stage.clone())
}

fn warm_up(stage: &mut Stage, frames: usize) {
    for _ in 0..frames {
        stage.show(Shot::WarmUp);
    }
}

/// Something of the plant, much larger than it ever is, and wholly inside the mask.
fn bush() -> CellSet {
    block(4, 9, 5, 4)
}

/// A bird: one cell outside the mask.
fn bird() -> CellSet {
    union(&[plant(1)[0], block(20, 4, 1, 1)])
}

// -------------------------------------------------------------- the 25 frames

#[test]
fn the_event_and_its_look_back_need_25_frames() {
    // 15 of them are the look-back, and there are more before that.
    for (frames, expected) in [(9, vec![]), (10, vec![1]), (11, vec![1]), (300, vec![1])] {
        assert_eq!(would_lose(&filtered(frames)), expected, "{frames}");
    }
}

/// Too little to show the event, but enough for doubt when nobody sees what comes next.
#[test]
fn one_unusual_frame_among_the_last_25_is_not_complete() {
    for (name, cells) in [("bird", bird()), ("bush", bush())] {
        let mut stage = filtered(30);
        stage.play(&[cells]);
        for since in 0..40 {
            assert_eq!(stage.verdict(1), USUAL, "{name}");
            let expected = if since < 25 { vec![] } else { vec![1] };
            assert_eq!(would_lose(&stage), expected, "{name}, {since} frames ago");
            stage.play(&plant(1));
        }
    }
}

/// Nobody is seen in a picture without contrast. It is blind below 5 grey levels, and then until 6.
#[test]
fn a_blind_picture_is_no_evidence() {
    for (spreads, expected) in [
        (&[499_u16][..], 1),
        (&[500], 0),
        (&[0, 599], 2),
        (&[0, 600], 1),
        (&[599], 0),
        (&[0, 600, 599], 1),
    ] {
        let mut stage = filtered(30);
        for spread in spreads {
            stage.spread = *spread;
            stage.play(&plant(1));
        }
        assert_eq!(stage.verdict(1), USUAL, "it is no doubt");
        stage.spread = 4_000;
        // The number of blind frames, all at the beginning.
        let clear = spreads.len() - expected;
        for since in clear..40 {
            let told = if expected == 0 || since >= 25 {
                vec![1]
            } else {
                vec![]
            };
            assert_eq!(
                would_lose(&stage),
                told,
                "{spreads:?}, {since} clear frames"
            );
            stage.play(&plant(1));
        }
    }
}

/// A frame without any movement is as good as one with the plant.
#[test]
fn quiet_frames_are_complete_evidence() {
    let mut stage = filtered(5);
    stage.play(&[QUIET; 40]);
    assert_eq!(would_lose(&stage), [1]);
}

type Doubt<'a> = &'a dyn Fn(&mut Stage);

/// Every doubt there is, long ago but in the event: it is shown, so there is nothing to keep.
#[test]
fn an_event_in_doubt_is_never_complete() {
    let person = report(0, valid(block(20, 4, 2, 5)));
    let doubts: [(&str, Doubt<'_>); 8] = [
        ("warm-up", &|stage| stage.show(Shot::WarmUp)),
        ("lost report", &|stage| stage.number += 1),
        ("light step", &|stage| stage.show(Shot::LightStep)),
        ("further step", &|stage| stage.show(Shot::FurtherStep)),
        ("settling", &|stage| stage.show(Shot::Settling(QUIET))),
        ("wide change", &|stage| stage.play(&[block(0, 0, 32, 5)])),
        ("three cells outside", &|stage| {
            stage.play(&[block(20, 4, 3, 1)]);
        }),
        ("only the detector", &|stage| {
            stage.show_with(Shot::Cells(QUIET), Some((&person, Medium)));
        }),
    ];
    for (name, doubt) in doubts {
        let mut stage = filtered(30);
        doubt(&mut stage);
        stage.play(&plant(60));
        assert_eq!(stage.verdict(1), NONE, "{name}");
        assert_eq!(lose(&mut stage), [0_u64; 0], "{name}");
        // The next event begins without it.
        open(&mut stage, 2, OURS);
        stage.play(&plant(10));
        assert_eq!(lose(&mut stage), [2], "{name}");
    }
}

#[test]
fn only_a_filtered_event_of_the_analysis_alone_is_complete() {
    for (raised_by, expected) in [
        (CAMERA, vec![]),
        (BOTH, vec![]),
        (analysis(Low), vec![1]),
        (analysis(Medium), vec![1]),
        (analysis(High), vec![1]),
    ] {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, 1, raised_by);
        stage.play(&plant(30));
        assert_eq!(stage.verdict(1), USUAL);
        assert_eq!(lose(&mut stage), expected, "{raised_by:?}");
    }
    // One that is still being judged, and one that is real.
    for (cells, verdict) in [(QUIET, Verdict::Pending), (block(20, 4, 3, 3), REAL)] {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, 1, OURS);
        stage.play(&[cells; 30]);
        assert_eq!(stage.verdict(1), verdict);
        assert_eq!(lose(&mut stage), [0_u64; 0]);
    }
}

/// By chance, against the rule written out over the list of frames.
#[test]
fn complete_evidence_equals_the_rule_over_the_list_of_frames() {
    let mut dice = Dice::new(858);
    let (mut complete, mut hidden) = (0, 0);
    for run in 0..60 {
        let mut stage = Stage::ready(plant_mask());
        // Whether a frame is one of the 25, for all since the look-back.
        let mut is_clean = vec![true; 15];
        let rare = [40, 120, 400][run % 3];
        open(&mut stage, 1, OURS);
        for frame in 0..120 {
            let odd = dice.roll(rare);
            match odd {
                0 => stage.play(&[bird()]),
                1 => stage.play(&[bush()]),
                2 if frame > 60 => stage.show(Shot::LightStep),
                3 if frame > 60 => stage.show(Shot::WarmUp),
                _ => stage.play(&plant(1)),
            }
            is_clean.push(odd > 3 || (odd > 1 && frame <= 60));
            let is_hidden = stage.verdict(1) == USUAL;
            let last = is_clean.iter().rev().take(25);
            let expected = is_hidden && last.filter(|clean| **clean).count() == 25;
            let told = would_lose(&stage);
            assert_eq!(told, vec![1; usize::from(expected)], "run {run}: {frame}");
            complete += u32::from(expected);
            hidden += u32::from(is_hidden && !expected);
        }
    }
    assert!(complete > 500 && hidden > 500, "{complete} {hidden}");
}

// ------------------------------------------------------- the video comes back

#[test]
fn the_warm_up_after_lost_video_is_no_news_only_with_complete_evidence() {
    for (is_told, frames, expected) in [(true, 30, USUAL), (false, 30, NONE), (true, 9, NONE)] {
        let mut stage = filtered(frames);
        if is_told {
            lose(&mut stage);
        }
        warm_up(&mut stage, 25);
        stage.play(&plant(20));
        assert_eq!(stage.verdict(1), expected, "{is_told} {frames}");
    }
}

/// Whoever is there when the camera is back is seen.
#[test]
fn after_the_warm_up_every_frame_is_judged_again() {
    let table: [(&str, Shot, Verdict); 4] = [
        ("person", Shot::Cells(block(20, 4, 2, 5)), REAL),
        ("light", Shot::LightStep, NONE),
        ("wide", Shot::Cells(block(0, 0, 32, 5)), NONE),
        ("another warm-up", Shot::WarmUp, NONE),
    ];
    for (name, shot, expected) in table {
        let mut stage = filtered(30);
        lose(&mut stage);
        warm_up(&mut stage, 25);
        stage.play(&plant(1));
        for _ in 0..3 {
            stage.show(shot);
        }
        assert_eq!(stage.verdict(1), expected, "{name}");
    }
    // Something outside before the loss still counts together with what comes after it.
    let mut stage = filtered(30);
    for gap in [40, 40, 40, 30] {
        stage.play(&[bird()]);
        stage.play(&plant(gap));
    }
    assert_eq!(lose(&mut stage), [1]);
    warm_up(&mut stage, 25);
    assert_eq!(stage.verdict(1), USUAL);
    stage.play(&[bird()]);
    assert_eq!(stage.verdict(1), NONE, "5 frames of the event");
}

/// A frame that came before the camera was lost, or after it, was not read.
#[test]
fn a_report_that_is_missing_after_lost_video_is_doubt() {
    for before in [0, 1, 25] {
        let mut stage = filtered(30);
        lose(&mut stage);
        warm_up(&mut stage, before);
        stage.number += 1;
        warm_up(&mut stage, 1);
        assert_eq!(stage.last(1), Some(Finding::MissingFrames), "{before}");
    }
}

/// A camera that comes back in night mode, with a mask that is too large there: the event is shown in the warm-up,
/// and nothing that is shown is named as complete.
#[test]
fn an_event_that_is_shown_during_the_warm_up_is_not_named_at_the_next_loss() {
    let mut stage = filtered(30);
    assert_eq!(lose(&mut stage), [1]);
    let _ = stage.judge.events[0].found(Finding::MaskTooLarge);
    warm_up(&mut stage, 1);
    assert_eq!(stage.judge.events[0].verdict, NONE);
    assert_eq!(lose(&mut stage), [0_u64; 0]);
}

/// The decoder gives its last second only when its input ends, long after the loss.
#[test]
fn the_last_frames_of_lost_video_are_judged_and_the_event_with_them() {
    let word = |stage: &mut Stage| {
        let mut found = vec![];
        stage.judge.judge_last_frames(&mut found);
        stage.judge.lose_video(&mut found);
        let told = found.iter();
        told.map(|j| (j.verdict(), j.is_complete))
            .collect::<Vec<_>>()
    };
    let plant = plant(30);
    for (last, expected) in [
        (plant[0], vec![(USUAL, true)]),
        (bird(), vec![(NONE, false)]),
    ] {
        for closes in [false, true] {
            let mut stage = filtered(30);
            assert_eq!(word(&mut stage), [(USUAL, true)]);
            stage.play(&[plant[1], last]);
            assert_eq!(stage.verdict(1), USUAL);
            if closes {
                stage.close_at(1, stage.now + 5_000);
                assert_eq!(stage.verdict(1), USUAL, "it waits for the next word");
            }
            assert_eq!(word(&mut stage), expected, "closed {closes}");
            // What is shown is said once.
            let expected: Vec<_> = expected.iter().copied().filter(|word| word.1).collect();
            assert_eq!(word(&mut stage), expected);
        }
    }
    // New video with too few frames is another matter: the engine hears of it by the lease.
    let mut stage = filtered(30);
    lose(&mut stage);
    warm_up(&mut stage, 25);
    stage.play(&plant[..3]);
    assert_eq!(word(&mut stage), []);
}

#[test]
fn video_that_went_unseen_after_the_loss_is_doubt() {
    let doubt = |stage: &mut Stage| {
        let mut found = vec![];
        stage.judge.doubt_loss(&mut found);
        found.iter().map(|j| j.verdict()).collect::<Vec<_>>()
    };
    for (warm, tail) in [(0, 0), (3, 0), (0, 2)] {
        let mut stage = filtered(30);
        assert_eq!(doubt(&mut stage), [], "nothing is lost yet");
        lose(&mut stage);
        warm_up(&mut stage, warm);
        stage.play(&plant(tail));
        assert_eq!(doubt(&mut stage), [NONE], "{warm} {tail}");
        assert_eq!(doubt(&mut stage), []);
        assert_eq!(lose(&mut stage), [0_u64; 0]);
    }
    // After the first frame that was judged, the loss is over.
    let mut stage = filtered(30);
    lose(&mut stage);
    warm_up(&mut stage, 25);
    stage.play(&plant(1));
    assert_eq!(doubt(&mut stage), []);
}

/// The engine keeps it for 30 s and can still show it.
#[test]
fn a_closed_event_that_was_named_is_in_doubt_too() {
    let mut stage = filtered(30);
    stage.close(1);
    stage.play(&[QUIET; 3]);
    assert!(stage.judge.events.is_empty(), "it is over");
    assert_eq!(lose(&mut stage), [1]);
    let mut found = vec![];
    stage.judge.doubt_loss(&mut found);
    let told = found.iter().map(|j| (j.event, j.finding, j.is_complete));
    assert!(told.eq([(id(1), Finding::MissingFrames, false)]));
    assert_eq!(lose(&mut stage), [0_u64; 0], "it is shown now");
}

/// No frame says that time goes on while video is lost.
#[test]
fn a_closed_event_is_forgotten_30_s_after_its_close_without_a_frame() {
    let mut stage = filtered(30);
    stage.close(1);
    let at = stage.now;
    stage.play(&[QUIET; 3]);
    for (after, expected) in [(29_999, vec![1]), (30_000, vec![])] {
        stage.judge.pass_time(MonoMs::from_millis(at + after));
        assert_eq!(would_lose(&stage), expected, "{after}");
    }
    assert!(stage.judge.settled.is_empty());
}

/// The 25 frames begin anew after the gap.
#[test]
fn lost_video_that_comes_back_needs_25_new_frames() {
    let mut stage = filtered(30);
    assert_eq!(lose(&mut stage), [1]);
    assert_eq!(lose(&mut stage), [1], "twice");
    warm_up(&mut stage, 25);
    assert_eq!(would_lose(&stage), [1], "nothing was judged since");
    for frames in 1..40 {
        stage.play(&plant(1));
        let expected = if frames < 25 { vec![] } else { vec![1] };
        assert_eq!(would_lose(&stage), expected, "{frames}");
    }
}

/// Frames that were only late go on where the last one was.
#[test]
fn a_late_frame_without_a_warm_up_ends_complete_evidence() {
    let mut stage = filtered(30);
    lose(&mut stage);
    stage.play(&plant(1));
    warm_up(&mut stage, 1);
    assert_eq!(stage.verdict(1), NONE);
    let mut stage = filtered(30);
    lose(&mut stage);
    stage.play(&[bird()]);
    assert_eq!(lose(&mut stage), [0_u64; 0]);
}

#[test]
fn a_camera_that_joins_ends_complete_evidence() {
    // before the camera is back, and after its warm-up
    for warm in [0, 25] {
        let mut stage = filtered(30);
        lose(&mut stage);
        warm_up(&mut stage, warm);
        stage.judge.join(id(1), BOTH, &mut stage.out);
        warm_up(&mut stage, 1);
        assert_eq!(stage.last(1), Some(Finding::MissingFrames), "{warm}");
        assert_eq!(lose(&mut stage), [0_u64; 0]);
    }
    let mut stage = filtered(30);
    lose(&mut stage);
    warm_up(&mut stage, 5);
    stage.judge.join(id(1), BOTH, &mut stage.out);
    assert_eq!(stage.verdict(1), NONE, "what was missing is doubt again");
    let mut stage = filtered(30);
    lose(&mut stage);
    stage.judge.join(id(1), BOTH, &mut stage.out);
    stage.close_at(1, stage.now + 5_000);
    assert_eq!(stage.verdict(1), NONE, "closed without a fresh frame");
    // Another sensitivity is no camera.
    let mut stage = filtered(30);
    lose(&mut stage);
    stage.judge.join(id(1), analysis(High), &mut stage.out);
    warm_up(&mut stage, 5);
    assert_eq!(stage.verdict(1), USUAL);
}

// ------------------------------------------------------------------- the close

/// The newest frame is 2 s old at the close, or older.
#[test]
fn an_event_that_closes_after_lost_video_stays_filtered_only_with_complete_evidence() {
    for (is_told, late, expected) in [
        (false, 2_000, USUAL),
        (false, 2_001, NONE),
        (true, 2_001, USUAL),
        (true, 125_000, USUAL),
    ] {
        let mut stage = filtered(30);
        if is_told {
            lose(&mut stage);
        }
        stage.close_at(1, stage.now - FRAME_MS + late);
        assert_eq!(stage.verdict(1), expected, "{is_told} {late}");
        // It is over when the camera comes back: nothing of that is about it.
        stage.now += late + 10_000;
        warm_up(&mut stage, 25);
        stage.play(&[block(20, 4, 2, 5); 5]);
        let expected = if is_told { USUAL } else { NONE };
        assert_eq!(stage.verdict(1), expected, "{is_told} {late}");
        assert!(stage.judge.events.is_empty());
    }
}

/// The engine keeps it for 30 s, and would show it when video is lost.
#[test]
fn an_event_that_was_judged_to_its_end_is_named_for_30_s_after_its_close() {
    let closed = |frames: usize| {
        let mut stage = filtered(frames);
        stage.close(1);
        (stage.now, stage)
    };
    let (at, mut stage) = closed(30);
    stage.play(&[QUIET; 3]);
    assert!(stage.judge.events.is_empty(), "it is over");
    // What comes later is not about it.
    stage.play(&[block(20, 4, 2, 5); 5]);
    warm_up(&mut stage, 5);
    while stage.now < at + 30_000 {
        stage.play(&[QUIET]);
        assert_eq!(would_lose(&stage), [1], "{}", stage.now - at);
    }
    stage.play(&[QUIET]);
    assert_eq!(would_lose(&stage), [0_u64; 0], "30 s");
    // Not one without complete evidence at its end: 15 + 6 + 3 frames, and then one more.
    for (frames, expected) in [(6, vec![]), (7, vec![1])] {
        let (_, mut stage) = closed(frames);
        stage.play(&[QUIET; 40]);
        assert_eq!(lose(&mut stage), expected, "{frames}");
    }
    // Nor one of the camera.
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(30));
    stage.close(1);
    stage.play(&[QUIET; 5]);
    assert_eq!(lose(&mut stage), [0_u64; 0]);
}

/// The video is back for a moment, too short for new evidence, and the engine still keeps the event: its lease
/// runs again and ends again.
#[test]
fn an_event_that_closed_during_lost_video_is_named_at_the_next_loss_too() {
    for (is_told, expected) in [(true, vec![1]), (false, vec![])] {
        let mut stage = filtered(30);
        if is_told {
            lose(&mut stage);
        }
        stage.close_at(1, stage.now + 2_000);
        stage.now += 5_000;
        warm_up(&mut stage, 25);
        stage.play(&plant(3));
        assert!(stage.judge.events.is_empty());
        assert_eq!(lose(&mut stage), expected);
    }
}

/// More events than the engine ever keeps: the newest are remembered, together with the open one.
#[test]
fn a_bounded_number_of_closed_events_is_remembered() {
    let mut stage = Stage::ready(plant_mask());
    stage.play(&plant(20));
    for event in 1..=20 {
        let [started, opened] = [stage.now - 3_000, stage.now].map(MonoMs::from_millis);
        let times = OpenTimes { started, opened };
        stage.judge.open(id(event), times, OURS, &mut stage.out);
        stage.play(&plant(3));
        assert_eq!(stage.verdict(event), USUAL);
    }
    let told = lose(&mut stage);
    // The 19th has closed, and its last frame is there.
    assert_eq!(told, (6..=20).collect::<Vec<_>>());
}

// ------------------------------------------------- rules, engine and judge

/// The plant moves for 40 frames, `last` is the last one, and then no video comes for `away`. The judge
/// speaks after 1.5 s if it `is_told`.
fn lost_with(last: CellSet, is_told: bool, away: u64) -> (Chain, Tracker, u64) {
    let mut chain = Chain::new(plant_mask(), Medium);
    let mut tracker = Tracker::new();
    let swaying = plant(40);
    for number in 0..81_u64 {
        let cells = match usize::try_from(number).unwrap() {
            80 => last,
            frame => frame.checked_sub(40).map_or(QUIET, |frame| swaying[frame]),
        };
        see(&mut chain, &mut tracker, number, number * FRAME_MS, cells);
    }
    let ended = 80 * FRAME_MS;
    assert_eq!(chain.verdicts(), [USUAL]);
    for ms in (250..=away).step_by(250) {
        if ms == 1_500 && is_told {
            let mut found = vec![];
            chain.judge.lose_video(&mut found);
            chain.tell(ended + ms, &found);
        }
        chain.wait(ended + ms);
    }
    (chain, tracker, ended + away)
}

fn see(chain: &mut Chain, tracker: &mut Tracker, number: u64, ms: u64, cells: CellSet) {
    tracker.observe(number, &cells);
    let frame = ValidFrame::for_test(cells, false, tracker.blobs(), tracker.joined());
    let mut seen = report(number, Activity::Valid(frame));
    seen.ended = tracker.ended();
    chain.see(ms, &seen, None);
}

#[test]
fn a_plant_stays_hidden_through_lost_video_and_somebody_in_the_last_frame_does_not() {
    let swaying = plant(1)[0];
    for (last, is_told, expected) in [
        (swaying, true, USUAL),
        (swaying, false, NONE),
        (bird(), true, NONE),
    ] {
        let (chain, _, _) = lost_with(last, is_told, 60_000);
        assert_eq!(chain.verdicts(), [expected]);
        let mut ends = chain.log.iter().filter(|t| t.change == Change::Closed);
        let end = ends.next().unwrap();
        assert_eq!(end.event.end_reason(), Some(EndReason::SourceLost));
    }
}

/// The camera is back after 10 s, within the time in which the engine still keeps the event.
#[test]
fn a_camera_that_comes_back_does_not_show_the_plant_of_before() {
    let (mut chain, mut tracker, mut ms) = lost_with(plant(1)[0], true, 10_000);
    for number in 81..106 {
        ms += FRAME_MS;
        chain.see(ms, &report(number, Activity::WarmingUp), None);
    }
    tracker.end_all();
    for number in 106..166 {
        ms += FRAME_MS;
        see(&mut chain, &mut tracker, number, ms, QUIET);
    }
    assert_eq!(chain.verdicts(), [USUAL]);
}

// ---------------------------------------------------------------- the switch

/// What the user does not want hidden is never named as complete, whatever was said before the switch.
#[test]
fn with_the_filter_off_no_evidence_is_complete() {
    let mut stage = filtered(40);
    assert_eq!(would_lose(&stage), [1]);
    let mut lost = stage.clone();
    assert_eq!(lose(&mut lost), [1]);
    for stage in [&mut stage, &mut lost] {
        stage.judge.set_filter(FilterSwitch::Off);
        assert_eq!(lose(stage), [0; 0], "without a frame");
        warm_up(stage, 1);
        assert_eq!(stage.verdict(1), NONE, "and shown with the next one");
        assert_eq!(would_lose(stage), [0; 0]);
    }
}

/// An event that is over keeps its verdict.
#[test]
fn the_switch_does_not_reach_an_event_that_was_judged_to_its_end() {
    let mut stage = filtered(40);
    stage.close(1);
    stage.play(&plant(5));
    stage.judge.set_filter(FilterSwitch::Off);
    stage.play(&plant(5));
    assert_eq!(lose(&mut stage), [1]);
}
