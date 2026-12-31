//! Attacks on #858: the judge over video that comes and goes, against the rule written over a list of frames.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::scene::{Dice, block, union};
use super::Sensitivity::Medium;
use super::stage::*;
use super::*;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Seen {
    Clean,
    Bird,
    Warm,
    /// A report is missing before this clean frame.
    Hole,
    /// Not a frame: the judge was told that video is lost.
    Lost,
}
use Seen::{Bird, Clean, Hole, Lost, Warm};

/// The frames at the end that count: whether the evidence is complete.
fn is_complete(seen: &[Seen]) -> bool {
    // Warm-ups right after a loss with complete evidence change nothing.
    let before = seen.iter().rposition(|s| !matches!(s, Warm | Lost));
    let Some(before) = before else { return false };
    let tail = &seen[before + 1..];
    if tail.contains(&Warm) {
        let lost = tail.iter().position(|s| *s == Lost);
        let warm = tail.iter().position(|s| *s == Warm);
        return lost < warm && lost.is_some() && is_complete(&seen[..=before]);
    }
    let mut clean = 0;
    for s in seen[..=before].iter().rev() {
        match s {
            Clean => clean += 1,
            Lost => {}
            // The gap is before this frame, so it is one of the new ones.
            Hole => return clean + 1 >= 25,
            _ => break,
        }
    }
    clean >= 25
}

/// Whether anything in the event is doubt.
fn is_doubt(seen: &[Seen]) -> bool {
    let warm = (0..seen.len()).filter(|at| seen[*at] == Warm);
    let unexcused = warm.into_iter().any(|at| {
        let start = seen[..at].iter().rposition(|s| !matches!(s, Warm | Lost));
        !start.is_some_and(|start| {
            let lost = seen[start + 1..at].iter().position(|s| *s == Lost);
            let warm = seen[start + 1..=at].iter().position(|s| *s == Warm);
            lost.is_some() && lost < warm && is_complete(&seen[..=start])
        })
    });
    let frames: Vec<_> = seen.iter().filter(|s| **s != Lost).collect();
    let dense = frames
        .windows(25)
        .any(|w| w.iter().filter(|s| ***s == Bird).count() >= 3);
    let birds = frames.iter().filter(|s| ***s == Bird).count();
    unexcused || dense || birds >= 5 || frames.contains(&&Hole)
}

#[test]
fn video_that_comes_and_goes_equals_the_rule_over_the_list_of_frames() {
    let mut dice = Dice::new(0x858);
    let bird = union(&[plant(1)[0], block(20, 4, 1, 1)]);
    let (mut complete, mut hidden, mut excused, mut shown) = (0, 0, 0, 0);
    for run in 0..100 {
        let mut stage = Stage::ready(plant_mask());
        let mut seen = vec![Clean; 15];
        let times = at_once(MonoMs::from_millis(stage.now));
        let ours = analysis(Medium);
        stage.judge.open(id(1), times, ours, &mut stage.out);
        // Filtered before anything else happens.
        stage.play(&plant(8));
        seen.extend([Clean; 8]);
        assert_eq!(
            stage.verdict(1),
            Verdict::Filtered(crate::events::FilterReason::UsualMotion)
        );
        for _ in 0..6 {
            for _ in 0..10 + dice.roll(50) {
                match dice.roll(if run % 2 == 0 { 90 } else { 400 }) {
                    0 | 1 => {
                        stage.play(&[bird]);
                        seen.push(Bird);
                    }
                    2 if dice.roll(4) == 0 => {
                        stage.number += 1;
                        stage.play(&plant(1));
                        seen.push(Hole);
                    }
                    _ => {
                        stage.play(&plant(1));
                        seen.push(Clean);
                    }
                }
                check(&stage, &seen, run, (&mut complete, &mut hidden));
            }
            if dice.roll(12) > 0 {
                let mut found = vec![];
                stage.judge.lose_video(&mut found);
                assert_eq!(
                    found.len(),
                    usize::from(is_complete(&seen) && !is_doubt(&seen))
                );
                seen.push(Lost);
            }
            stage.now += u64::from(dice.roll(20_000));
            for _ in 0..dice.roll(3) * 13 {
                stage.show(Shot::WarmUp);
                seen.push(Warm);
                check(&stage, &seen, run, (&mut complete, &mut hidden));
            }
            if seen.last() == Some(&Warm) && !is_doubt(&seen) {
                excused += 1;
            }
        }
        shown += u32::from(is_doubt(&seen));
    }
    assert!(
        complete > 300 && hidden > 300 && excused > 15 && shown > 15,
        "{complete} {hidden} {excused} {shown}"
    );
}

fn check(stage: &Stage, seen: &[Seen], run: u32, (complete, hidden): (&mut u32, &mut u32)) {
    let is_hidden = !is_doubt(seen);
    let tail = &seen[seen.len().saturating_sub(40)..];
    assert_eq!(
        stage.verdict(1) != Verdict::None,
        is_hidden,
        "run {run}: {tail:?}"
    );
    let mut found = vec![];
    stage.judge.clone().lose_video(&mut found);
    let expected = is_hidden && is_complete(seen);
    assert_eq!(found.len(), usize::from(expected), "run {run}: {tail:?}");
    *complete += u32::from(expected);
    *hidden += u32::from(is_hidden && !expected);
}
