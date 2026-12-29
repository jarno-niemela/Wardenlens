//! Attacks on the learned mask (#818): people who are seen through two gaps at
//! once, cameras that repeat pictures, long losses and gusts over the picture.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::grid::CellSet;
use super::super::scene::{Dice, Picture};
use super::super::{Activity, FrameTime, MotionAnalyser};
use super::scenes::*;
use crate::time::{DurationMs, MonoMs};

/// All of one height and speed: 5 per slot.
#[test]
fn people_who_are_wider_than_the_posts_teach_nothing() {
    let mut taught = Vec::new();
    for size in [(3, 5), (3, 7), (4, 7)] {
        for posts in [(2, 1), (3, 1), (3, 2), (3, 3)] {
            for speed in [0.2, 0.5] {
                let person = behind_posts(size, posts, speed);
                let learned = traffic(&spread(5, || person.clone()));
                if is_hidden(&learned, &person) {
                    taught.push((size, posts, speed, learned.len()));
                }
            }
        }
    }
    assert!(taught.is_empty(), "learned and hidden: {taught:?}");
}

/// The same with people of different width, height, speed and direction.
#[test]
fn different_people_who_are_wider_than_the_posts_are_not_hidden() {
    let mut dice = Dice::new(9);
    let person = |dice: &mut Dice| {
        let (width, height) = (3 + dice.roll(2), 5 + dice.roll(3));
        let size = (width.cast_signed(), height.cast_signed());
        let mut clip = behind_posts(size, (2, 1), between(dice, 0.2, 0.6));
        if dice.roll(2) == 0 {
            clip.reverse();
        }
        clip
    };
    let slots: Vec<_> = (0..12)
        .flat_map(|_| hits(&spread(5, || person(&mut dice))))
        .collect();
    let learned = learned_from(&slots, &SEVEN_HOURS, 3);
    let hidden = (0..24)
        .filter(|_| is_hidden(&learned, &person(&mut dice)))
        .count();
    assert_eq!(hidden, 0, "of 24 later people; {} cells", learned.len());
}

/// What the real analyser sees of somebody of `width`x60 pixels who walks at
/// `speed` pixels a frame behind posts of `post` pixels with gaps of `gap`.
fn pictures(width: usize, (gap, post): (usize, usize), speed: usize) -> Clip {
    let (wall, mut analyser) = (Picture::wall(), MotionAnalyser::new());
    let mut frames = Clip::new();
    for number in 0..40 + (320 + 2 * width) / speed {
        let mut picture = wall.clone();
        if let Some(walked) = number.checked_sub(40) {
            // Counted from `width` pixels left of the picture.
            let left = walked * speed;
            for x in left..left + width {
                if let Some(x) = x
                    .checked_sub(width)
                    .filter(|x| *x < 320 && x % (gap + post) < gap)
                {
                    picture.fill(x, 80, 1, 60, 30);
                }
            }
        }
        let at = u64::try_from(number).unwrap() * 200;
        let time = FrameTime {
            media: DurationMs::from_millis(at),
            arrival: MonoMs::from_millis(at),
        };
        let report = analyser.push(picture.frame(), time);
        frames.push(match report.activity {
            Activity::Valid(frame) => *frame.cells(),
            Activity::WarmingUp | Activity::LightStep(_) => QUIET,
        });
    }
    frames.split_off(40)
}

fn assert_pictures_are_not_hidden(width: usize, posts: (usize, usize), speed: usize) {
    let person = pictures(width, posts, speed);
    let learned = traffic(&spread(5, || person.clone()));
    assert!(!is_hidden(&learned, &person), "{} cells", learned.len());
}

/// 25 pixels a second behind posts of 20 pixels.
#[test]
fn pictures_of_people_who_are_wider_than_the_posts_teach_nothing() {
    assert_pictures_are_not_hidden(40, (20, 20), 5);
}

#[test]
fn pictures_of_people_who_are_as_wide_as_the_posts_teach_nothing() {
    assert_pictures_are_not_hidden(20, (20, 20), 4);
}

/// The decoder repeats pictures up to 5 per second.
#[test]
fn walkers_of_a_camera_with_few_pictures_a_second_are_not_hidden() {
    let mut dice = Dice::new(4);
    for repeats in [2.0, 3.0, 5.0] {
        for speed in [0.3, 0.5, 0.8] {
            let walk = |dice: &mut Dice| {
                let start = between(dice, 0.0, 5.0);
                clip((40.0 / speed) as usize, |k| {
                    let seen = start + (k / repeats).floor() * repeats;
                    area(-4.0 + speed * seen, 8.0, 2, 5)
                })
            };
            let slots: Vec<_> = (0..3)
                .flat_map(|_| hits(&spread(8, || walk(&mut dice))))
                .collect();
            let learned = learned_from(&slots, &SEVEN_HOURS, 3);
            assert!(!is_hidden(&learned, &walk(&mut dice)), "{repeats}, {speed}");
        }
    }
}

/// Small places all over the picture that move in the same gusts, with calm of
/// 4 s: shadows of leaves, or edges when the camera shakes. No limit stops it.
#[test]
fn gap_gusts_teach_places_over_half_of_the_picture() {
    let mut dice = Dice::new(4);
    let places: Vec<_> = (0..60)
        .map(|_| (f64::from(dice.roll(31)), f64::from(dice.roll(23))))
        .collect();
    let moved: CellSet = places
        .iter()
        .flat_map(|&(column, row)| area(column, row, 1, 1).iter().collect::<Vec<_>>())
        .collect();
    let gusts: Vec<_> = (0..48).map(|n| (n * 30, clip(10, |_| moved))).collect();
    let share = traffic(&play(1, &gusts)).grown().share();
    assert!(share > 0.4, "{share}");
}
