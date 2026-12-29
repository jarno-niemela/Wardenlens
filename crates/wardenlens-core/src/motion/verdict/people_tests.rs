//! The scenes of `spikes/video-analysis/learn_check.py`: a mask is learned from
//! traffic or wind, and the next event is judged with it. Where the prototype
//! filters a streak or a light change, this judge still shows the event.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::Activity;
use super::super::analyser::MotionAnalyser;
use super::super::frame::FrameTime;
use super::super::grid::CellSet;
use super::super::mask::MotionMask;
use super::super::mask::scenes::{
    Clip, QUIET, SEVEN_HOURS, area, behind_posts, clip, hits, mask_from, spread, windy,
};
use super::super::scene::{Dice, Picture};
use super::stage::*;
use super::*;
use crate::time::{DurationMs, MonoMs};

/// What `times` equal passes in 3 slots of 7 hours teach.
fn after(times: usize, pass: &Clip) -> MotionMask {
    mask_from(&hits(&spread(times, || pass.clone())), &SEVEN_HOURS, 3)
}

/// A cloth that has been in the wind for days.
fn cloth_mask() -> MotionMask {
    mask_from(&hits(&windy(5.0)), &SEVEN_HOURS, 3)
}

/// Whole steps of `per` in `value`.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "small numbers"
)]
fn steps(value: f64, per: f64) -> i32 {
    (value / per) as i32
}

fn when(is_there: bool, cells: CellSet) -> CellSet {
    if is_there { cells } else { QUIET }
}

#[test]
fn a_learned_cloth_is_filtered() {
    assert_eq!(judged(&cloth_mask(), &plant(60)), USUAL);
}

type Extra = fn(f64) -> CellSet;

#[test]
fn somebody_beside_a_moving_cloth_is_not_filtered() {
    let close = |k: f64, speed: f64| {
        let shown = (speed * (k - 39.0)).min(9.0);
        when((40.0..65.0).contains(&k), area(32.0 - shown, 6.0, 9, 18))
    };
    let table: [(&str, Extra, Verdict); 4] = [
        (
            "48 cells pass in 2 frames",
            |k| when((5.0..7.0).contains(&k), area(3.0 * k + 3.0, 6.0, 6, 8)),
            NONE,
        ),
        (
            "a distant walker, 1 cell in 2 of 5 frames",
            |k| when(k % 5.0 < 2.0, area(12.0 + k / 5.0, 14.0, 1, 1)),
            NONE,
        ),
        (
            "somebody enters the mask from outside",
            |k| area(20.0 - k / 4.0, 9.0, 2, 4),
            REAL,
        ),
        (
            "somebody starts inside and leaves",
            |k| area(6.0 + k / 4.0, 9.0, 2, 4),
            REAL,
        ),
    ];
    let mask = cloth_mask();
    let beside = |extra: &dyn Fn(f64) -> CellSet| {
        let extra = clip(90, extra);
        judged(&mask, &plant_and(90, |k| extra[k]))
    };
    for (name, extra, expected) in table {
        assert_eq!(beside(&extra), expected, "{name}");
    }
    for speed in [2.0, 3.0] {
        let verdict = beside(&|k| close(k, speed));
        assert!(verdict == NONE || verdict == REAL, "171 cells for 5 s");
    }
}

/// Runners and people who are seen now and then, alone and beside the cloth.
#[test]
fn short_sightings_are_not_filtered() {
    let run = |width: i32, height: i32, speed: f64| {
        let left = -f64::from(width);
        clip(50, |k| area(left + speed * (k + 1.0), 6.0, width, height))
    };
    let blink = |seen: f64, of: f64| clip(90, |k| when(k % of < seen, area(k / 3.0, 8.0, 2, 5)));
    let sightings = |every: f64, step: f64| {
        clip(100, |k| {
            when(k % every == 0.0, area(step * k / every, 8.0, 2, 5))
        })
    };
    let scenes = [
        run(2, 4, 3.0),
        run(2, 5, 4.0),
        run(3, 8, 4.0),
        run(4, 13, 5.0),
        run(5, 16, 6.0),
        run(5, 16, 7.0),
        run(4, 12, 8.0),
        blink(2.0, 5.0),
        blink(1.0, 4.0),
        sightings(10.0, 3.0),
        sightings(20.0, 6.0),
        // Streaks for the prototype:
        sightings(30.0, 0.0),
        clip(40, |k| when(k < 2.0, area(9.0, 8.0, 2, 5))),
    ];
    let mask = cloth_mask();
    for (scene, frames) in scenes.iter().enumerate() {
        let beside = plant_and(frames.len(), |k| frames[k]);
        for (mask, frames) in [
            (&MotionMask::new(), frames),
            (&mask, frames),
            (&mask, &beside),
        ] {
            let verdict = judged(mask, frames);
            assert!(verdict == NONE || verdict == REAL, "scene {scene}");
        }
    }
}

/// Who came like this for days teaches nothing, and the next one is real.
#[test]
fn people_who_pass_every_day_stay_real() {
    let near = clip(75, |k| {
        area(
            15.0 - (k / 20.0).floor(),
            6.0,
            1 + steps(k, 10.0),
            2 + steps(k, 8.0),
        )
    });
    let far = clip(80, |k| {
        area(15.0, 9.0, 1 + steps(k, 20.0), 2 + steps(k, 20.0))
    });
    let end_on = clip(75, |k| {
        area(
            15.0,
            8.0 + k / 30.0,
            2 + steps(k.min(38.0), 38.0),
            3 + steps(k, 26.0),
        )
    });
    let doorway = clip(25, |k| area(10.0 + k / 5.0, 8.0, 3, 6));
    let crossing = clip(64, |k| area(k / 2.0, 12.0, 2, 4));
    let table = [
        ("approach", 4, near),
        ("from far away", 4, far),
        ("end on", 4, end_on),
        ("doorway", 6, doorway),
        ("crossing", 4, crossing),
        ("posts of 1", 5, behind_posts((3, 5), (3, 1), 0.3)),
        ("posts of 4", 5, behind_posts((2, 4), (3, 4), 0.3)),
        ("posts of 3", 5, behind_posts((4, 6), (3, 3), 0.3)),
    ];
    for (name, times, person) in table {
        assert_eq!(judged(&after(times, &person), &person), REAL, "{name}");
    }
}

/// Accepted (ADR 0017, residual risks 2 and 3): who moves in the same way in the
/// same few cells for days is learned and then filtered, but not after one hour.
#[test]
fn gap_people_who_always_move_in_one_small_place_are_filtered() {
    let table = [
        (
            "a gap of 3 cells",
            clip(16, |k| area(14.0 + k / 5.0, 10.0, 2, 4)),
        ),
        (
            "works in one place",
            clip(300, |k| area(12.0 + (k / 5.0).floor() % 2.0, 10.0, 2, 4)),
        ),
        ("posts of 5", behind_posts((3, 5), (3, 5), 0.3)),
        ("slits of 1", behind_posts((2, 5), (1, 3), 0.25)),
    ];
    for (name, person) in table {
        let slots = hits(&spread(4, || person.clone()));
        assert_eq!(
            judged(&mask_from(&slots, &[0], 12), &person),
            REAL,
            "{name}"
        );
        assert_eq!(judged(&after(5, &person), &person), USUAL, "{name}");
    }
}

/// Plays pictures through the real analyser: 40 calm ones, then `paint` from the
/// moment the event opens, which closes after 35 frames.
fn filmed(mask: &MotionMask, paint: impl Fn(usize, &mut Picture)) -> Verdict {
    let (wall, mut dice) = (Picture::wall().with_chroma(140), Dice::new(6));
    let walls = [(); 3].map(|()| wall.noisy(&mut dice));
    let (mut analyser, mut judge) = (MotionAnalyser::new(), MotionJudge::new());
    let mut out = Vec::new();
    for number in 0..80_usize {
        let at = 200 * u64::try_from(number).unwrap();
        let time = FrameTime {
            media: DurationMs::from_millis(at),
            arrival: MonoMs::from_millis(at),
        };
        match number {
            40 => judge.open(id(1), at_once(time.arrival), CAMERA, &mut out),
            75 => judge.close(id(1), time.arrival, &mut out),
            _ => {}
        }
        let mut picture = walls[number % 3].clone();
        if let Some(frame) = number.checked_sub(40) {
            paint(frame, &mut picture);
        }
        let report = analyser.push(picture.frame(), time);
        let is_valid = matches!(report.activity, Activity::Valid(_) | Activity::LightStep(_));
        assert_eq!(is_valid, number >= 25);
        judge.observe(&report, None, time.arrival, mask, &mut out);
    }
    out.last().map_or(Verdict::Pending, |last| last.verdict())
}

/// The cloth swings between columns 5 and 8.
fn swing(frame: usize, picture: &mut Picture) {
    picture.fill(50 + frame / 2 % 2 * 10, 100, 30, 30, 200);
}

#[test]
fn a_filmed_cloth_is_filtered_and_somebody_beside_it_is_real() {
    let mask = cloth_mask();
    assert_eq!(filmed(&mask, swing), USUAL);
    let walker = |frame: usize, picture: &mut Picture| {
        swing(frame, picture);
        if frame >= 20 {
            picture.fill(300 - (frame - 20) * 8, 90, 20, 60, 30);
        }
    };
    assert_eq!(filmed(&mask, walker), REAL);
}

/// A lamp from the left; the wall is not lit evenly.
fn lamp(picture: &mut Picture) {
    for x in 0..320 {
        let level = u8::try_from(230 - x / 2).unwrap();
        for y in (x % 3..240).step_by(3) {
            picture.fill(x, y, 1, 2, level);
        }
    }
}

/// The lamp may have been switched on by a person, so it hides nothing.
#[test]
fn a_filmed_lamp_is_shown_alone_and_beside_the_cloth() {
    let mask = cloth_mask();
    assert_eq!(filmed(&mask, |_, picture| lamp(picture)), NONE);
    let beside = |frame: usize, picture: &mut Picture| {
        if frame >= 10 {
            lamp(picture);
        }
        swing(frame, picture);
    };
    assert_eq!(filmed(&mask, beside), NONE);
}

#[test]
fn a_filmed_person_after_a_lamp_is_real_and_a_covered_lens_is_doubt() {
    let mask = cloth_mask();
    let person = |frame: usize, picture: &mut Picture| {
        lamp(picture);
        if frame >= 20 {
            picture.fill((frame - 20) * 12, 100, 30, 90, 30);
        }
    };
    assert_eq!(filmed(&mask, person), REAL);
    let covered = |frame: usize, picture: &mut Picture| {
        swing(frame, picture);
        if frame >= 20 {
            picture.fill(0, 0, 320, 240, 15);
        }
    };
    assert_eq!(filmed(&mask, covered), NONE);
}
