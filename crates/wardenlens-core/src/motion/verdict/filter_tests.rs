//! The switch `filter` of a camera (ADR 0017 sections 8 and 12): off means that nothing is
//! filtered, and that this is the last doubt that is looked for.

use super::super::grid::CellSet;
use super::super::mask::scenes::{QUIET, area};
use super::stage::*;
use super::*;

/// An event with the usual motion, `frames` frames after its open.
fn running(filter: FilterSwitch, frames: usize) -> Stage {
    let mut stage = Stage::ready(plant_mask());
    stage.judge.set_filter(filter);
    stage.open(1);
    stage.play(&plant(frames));
    stage
}

fn findings(stage: &Stage) -> Vec<Finding> {
    stage.out.iter().map(|j| j.finding).collect()
}

fn person() -> CellSet {
    area(20.0, 8.0, 2, 5)
}

#[test]
fn usual_motion_is_shown_while_the_filter_is_off() {
    let stage = running(FilterSwitch::Off, 20);
    assert_eq!(findings(&stage), [Finding::FilterOff], "said once");
    assert_eq!(stage.verdict(1), NONE);
    let stage = running(FilterSwitch::On, 20);
    assert_eq!(findings(&stage), [Finding::UsualMotion]);
}

#[test]
fn an_event_that_is_hidden_is_shown_with_the_next_frame_however_old_it_is() {
    // After 10 s an event that still waits gets no verdict any more, but this one has one.
    for frames in [10, 49, 50, 51, 300] {
        let mut stage = running(FilterSwitch::On, frames);
        assert_eq!(stage.verdict(1), USUAL);
        stage.judge.set_filter(FilterSwitch::Off);
        assert_eq!(stage.verdict(1), USUAL, "not before a frame");
        stage.play(&[QUIET]);
        assert_eq!(stage.last(1), Some(Finding::FilterOff), "{frames}");
    }
}

/// The event is judged from frames that were there before, and none has come since the switch.
#[test]
fn an_event_that_opens_right_after_the_switch_is_not_filtered() {
    let mut stage = Stage::ready(plant_mask());
    stage.play(&plant(10));
    stage.judge.set_filter(FilterSwitch::Off);
    stage.open_at(1, stage.now - 800);
    assert_eq!(findings(&stage), [Finding::FilterOff]);
}

#[test]
fn on_again_filters_only_what_has_not_seen_it_off() {
    let mut stage = running(FilterSwitch::Off, 10);
    stage.judge.set_filter(FilterSwitch::On);
    stage.play(&plant(20));
    stage.close(1);
    stage.play(&plant(3));
    assert_eq!(findings(&stage), [Finding::FilterOff]);
    // The look-back of 15 frames belongs to an event.
    for (pause, expected) in [(14, Finding::FilterOff), (15, Finding::UsualMotion)] {
        let mut stage = Stage::new(plant_mask());
        stage.judge.set_filter(FilterSwitch::Off);
        stage.play(&[QUIET; 40]);
        stage.judge.set_filter(FilterSwitch::On);
        stage.play(&vec![QUIET; pause]);
        stage.open(1);
        stage.play(&plant(10));
        assert_eq!(stage.last(1), Some(expected), "{pause}");
    }
}

/// Without a switch that is off, these events are not filtered either.
#[test]
fn every_other_reason_comes_before_the_switch() {
    let mut stage = running(FilterSwitch::Off, 0);
    stage.play(&plant_and(10, |_| person()));
    assert_eq!(stage.last(1), Some(Finding::MovedOutside));
    let mut stage = running(FilterSwitch::Off, 0);
    stage.show(Shot::WarmUp);
    stage.play(&plant(20));
    assert_eq!(findings(&stage), [Finding::MissingFrames]);
    // Nothing moved, or the usual motion came after 10 s: no evidence in time.
    for late in [0, 20] {
        let mut stage = running(FilterSwitch::Off, 0);
        stage.play(&[QUIET; 52]);
        stage.play(&plant(late));
        assert_eq!(findings(&stage), [Finding::NoEvidence]);
    }
}

/// The deadline of 10 s is the same frame for both: with the switch off exactly those events have it
/// as their only doubt that would be filtered otherwise.
#[test]
fn the_switch_moves_no_deadline() {
    let mut seen = Vec::new();
    for quiet in 40..=52 {
        let [on, off] = [FilterSwitch::On, FilterSwitch::Off].map(|filter| {
            let mut stage = running(filter, 0);
            stage.play(&vec![QUIET; quiet]);
            stage.play(&plant(20));
            findings(&stage)
        });
        let expected = match on[..] {
            [Finding::UsualMotion] => Finding::FilterOff,
            [Finding::NoEvidence] => Finding::NoEvidence,
            _ => panic!("{on:?}"),
        };
        assert_eq!(off, [expected], "{quiet}");
        seen.push(expected);
    }
    seen.dedup();
    assert_eq!(seen, [Finding::FilterOff, Finding::NoEvidence]);
}

#[test]
fn another_doubt_or_a_reason_takes_the_word_back() {
    let mut stage = running(FilterSwitch::Off, 10);
    stage.show(Shot::WarmUp);
    stage.play(&plant(10));
    let expected = [Finding::FilterOff, Finding::MissingFrames];
    assert_eq!(findings(&stage), expected, "each once");
    assert_eq!(stage.verdict(1), NONE);
    let mut stage = running(FilterSwitch::Off, 10);
    stage.play(&plant_and(10, |_| person()));
    assert_eq!(stage.verdict(1), REAL);
    stage.show(Shot::WarmUp);
    assert_eq!(stage.verdict(1), REAL);
}

#[test]
fn the_name_for_the_log() {
    assert_eq!(Finding::FilterOff.as_str(), "filter_off");
}
