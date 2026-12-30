//! Attacks on the judge as #847 changed it: the same random scenes for every kind of event.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, LightStep, Report, StepCause, ValidFrame};
use super::super::grid::CellSet;
use super::super::mask::scenes::QUIET;
use super::super::scene::{Dice, block, union};
use super::Sensitivity::{High, Low, Medium};
use super::stage::*;
use super::*;

const FRAMES: usize = 90;

#[derive(Clone, Copy)]
struct Moment {
    shot: Shot,
    /// What the raising method reports with it: cells, or a further light step.
    detector: Option<Result<CellSet, ()>>,
}

fn pick(dice: &mut Dice, from: &[u32]) -> u32 {
    let sides = u32::try_from(from.len()).unwrap();
    from[usize::try_from(dice.roll(sides)).unwrap()]
}

fn scene(dice: &mut Dice) -> Vec<Moment> {
    let swaying = plant(FRAMES);
    let steps = pick(dice, &[0, 0, 0, 30]);
    let strangers = pick(dice, &[0, 0, 20, 120]);
    let seen_only = pick(dice, &[0, 0, 15]);
    (0..FRAMES)
        .map(|frame| {
            let usual = match dice.roll(4) {
                0 => QUIET,
                1 => block(6, 11, 1, 1),
                _ => swaying[frame],
            };
            let stranger = if dice.roll(1_000) < strangers {
                block(14 + u8::try_from(dice.roll(10)).unwrap(), 4, 1, 1)
            } else {
                QUIET
            };
            let shot = match dice.roll(1_000) {
                n if n < steps => Shot::FurtherStep,
                n if n < 2 * steps => Shot::LightStep,
                _ => Shot::Cells(union(&[usual, stranger])),
            };
            let detector = (dice.roll(1_000) < seen_only).then(|| {
                if dice.roll(4) == 0 {
                    Err(())
                } else {
                    Ok(block(20, 15, 2, 2))
                }
            });
            Moment { shot, detector }
        })
        .collect()
}

/// The findings about an event that opens with frame 20.
fn play(
    scene: &[Moment],
    raised_by: RaisedBy,
    has_detector: bool,
    is_plain_step: bool,
) -> Vec<Finding> {
    let mut stage = Stage::ready(plant_mask());
    for (frame, moment) in scene.iter().enumerate() {
        if frame == 20 {
            let times = at_once(MonoMs::from_millis(stage.now));
            stage.judge.open(id(1), times, raised_by, &mut stage.out);
        }
        let seen = moment.detector.filter(|_| has_detector);
        let detector = seen.map(|seen| {
            let activity = match seen {
                Ok(cells) => Activity::Valid(ValidFrame::for_test(cells, false, &[], &[])),
                Err(()) => Activity::LightStep(LightStep {
                    cause: StepCause::Brightness,
                    changed: QUIET,
                }),
            };
            Report {
                frame: 0,
                mode: Mode::Day,
                is_plain: false,
                spread: 4_000,
                is_step_while_settling: seen.is_err(),
                is_repeat: false,
                ended: &[],
                activity,
            }
        });
        let shot = match moment.shot {
            Shot::FurtherStep if is_plain_step => Shot::LightStep,
            shot => shot,
        };
        stage.show_with(shot, detector.as_ref().map(|report| (report, Medium)));
    }
    stage.close(1);
    stage.play(&[QUIET; 3]);
    stage
        .out
        .iter()
        .map(|judgement| judgement.finding)
        .collect()
}

#[test]
fn camera_verdicts_do_not_change_and_every_doubt_of_the_analysis_is_shown() {
    let mut dice = Dice::new(847);
    let (mut hidden, mut only_ours, mut only_high) = (0, 0, 0);
    for run in 0..50 {
        let scene = scene(&mut dice);
        // As it was before #847: no detector, and a further step like any other.
        let before = play(&scene, CAMERA, false, true);
        assert_eq!(play(&scene, CAMERA, true, false), before, "run {run}");
        let is_hidden = |found: &[Finding]| found.last().unwrap().verdict() == USUAL;
        let is_doubt = scene[5..]
            .iter()
            .any(|moment| matches!(moment.shot, Shot::FurtherStep) || moment.detector.is_some());
        for raised_by in [BOTH, analysis(Low), analysis(Medium), analysis(High)] {
            let ours = play(&scene, raised_by, true, false);
            if is_doubt {
                assert!(!is_hidden(&ours), "run {run} {raised_by:?}: {ours:?}");
                only_ours += u32::from(is_hidden(&before));
            } else if raised_by == analysis(High) {
                // One cell is enough to hide it, but not what is real or doubtful otherwise.
                let is_kept = is_hidden(&before) || before.last() == Some(&Finding::NoEvidence);
                assert!(
                    !is_hidden(&ours) || is_kept,
                    "run {run}: {before:?} {ours:?}"
                );
                only_high += u32::from(is_hidden(&ours) && !is_hidden(&before));
            } else {
                assert_eq!(ours, before, "run {run} {raised_by:?}");
            }
            hidden += u32::from(is_hidden(&ours));
        }
    }
    assert!(
        hidden > 50 && only_ours > 10,
        "{hidden} {only_ours} {only_high}"
    );
}
