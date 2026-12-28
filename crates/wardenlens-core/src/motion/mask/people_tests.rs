//! People do not teach the mask, however often they come (ADR 0017 section 4).
//! What still does is residual risk 3 there, and is kept here as `gap_` tests.
#![expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "test code over synthetic data"
)]
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::scene::Dice;
use super::scenes::*;

/// Asserts that nothing is learned from the same clip, `times` per slot, in more
/// hours than the learning needs.
fn assert_teaches_nothing(name: &str, times: usize, person: &Clip) {
    let learned = traffic(&spread(times, || person.clone()));
    assert!(learned.is_empty(), "{name}, {times} per slot: {learned:?}");
}

/// Somebody who is seen only on a stretch of `way` cells.
fn on_a_stretch(width: i32, height: i32, way: i32, frames: usize) -> Clip {
    let seen = area(0.0, 6.0, way, height);
    let speed = f64::from(way + width) / f64::from(u32::try_from(frames).unwrap());
    let start = -f64::from(width);
    let at = |k: f64| overlap(&area(start + speed * k, 6.0, width, height), &seen);
    clip(frames, at)
}

/// Whole cells added every `per` frames.
fn steps(k: f64, per: f64) -> i32 {
    i32::try_from((0..100).take_while(|n| f64::from(n + 1) * per <= k).count()).unwrap()
}

fn walk_in() -> Clip {
    clip(40, |k| {
        let wide = 1 + steps(k, 8.0);
        area(16.0 - f64::from(wide) / 2.0, 7.0, wide, 3 + steps(k, 4.0))
    })
}

fn visitor(seconds: usize) -> Clip {
    let stand = clip(seconds * 5, |k| {
        area(13.0 + (k / 5.0).floor() % 2.0, 7.0, 6, 13)
    });
    let leave = walk_in().into_iter().rev();
    walk_in().into_iter().chain(stand).chain(leave).collect()
}

#[test]
fn crossing_50_times_teaches_nothing() {
    let walker = clip(64, |k| area(k / 2.0, 12.0, 2, 4));
    let slot = hits(&play(
        1,
        &(0..5)
            .map(|n| (n * 290, walker.clone()))
            .collect::<Vec<_>>(),
    ));
    // 5 crossings in each of 3 slots of 7 hours are 105.
    assert!(learned_from(&slot, &SEVEN_HOURS, 3).is_empty());
    assert!(hit_cells(&slot[0]).is_empty());
}

#[test]
fn a_whole_picture_change_teaches_nothing() {
    let wide = clip(20, |k| area(5.0 + (k / 2.0).floor() % 2.0, 5.0, 12, 10));
    assert_eq!(wide[0].len(), 120);
    assert_teaches_nothing("wide change", 8, &wide);
}

#[test]
fn approaches_and_visits_teach_nothing() {
    let near = clip(75, |k| {
        let column = 15 - steps(k, 20.0);
        area(
            f64::from(column),
            6.0,
            1 + steps(k, 10.0),
            2 + steps(k, 8.0),
        )
    });
    for times in 1..=4 {
        assert_teaches_nothing("approach", times, &near);
    }
    let back: Clip = near.iter().rev().copied().collect();
    let both_ways = play(1, &[(100, near), (700, back)]);
    assert!(traffic(&both_ways).is_empty(), "there and back");
    let slow = clip(225, |k| {
        let wide = 1 + steps(k, 45.0);
        area(16.0 - f64::from(wide) / 2.0, 8.0, wide, 2 + steps(k, 25.0))
    });
    assert_teaches_nothing("slow approach", 1, &slow);
    for seconds in [10, 20, 30, 40] {
        assert_teaches_nothing("visitor at the door", 1, &visitor(seconds));
    }
}

#[test]
fn people_on_short_or_end_on_paths_teach_nothing() {
    let doorway = clip(25, |k| area(10.0 + k / 5.0, 8.0, 3, 6));
    let end_on = clip(75, |k| {
        area(
            15.0,
            8.0 + k / 30.0,
            2 + i32::from(k >= 38.0),
            3 + steps(k, 26.0),
        )
    });
    let farther = clip(50, |k| {
        area(
            15.0,
            8.0 + k / 25.0,
            2 + i32::from(k >= 25.0),
            4 + steps(k, 17.0),
        )
    });
    let far = clip(80, |k| {
        area(15.0, 9.0, 1 + steps(k, 20.0), 2 + steps(k, 20.0))
    });
    let sway = clip(300, |k| area(13.0 + (k / 5.0).floor() % 2.0, 7.0, 6, 13));
    for (name, person, times) in [
        ("doorway of 5 cells", doorway, 6),
        ("close, 12 cells of a path", on_a_stretch(5, 14, 12, 20), 6),
        ("close, 10 cells of a path", on_a_stretch(4, 12, 10, 15), 6),
        ("end-on, 2x3 to 3x5 cells", end_on, 4),
        ("end-on, 2x4 to 3x6 cells", farther, 4),
        ("comes from far away", far, 4),
        ("sways close to the camera", sway, 4),
    ] {
        assert_teaches_nothing(name, times, &person);
    }
}

#[test]
fn somebody_who_walks_in_and_stays_for_23_minutes_teaches_nothing() {
    let mut person = clip(20, |k| area(k / 2.0, 10.0, 2, 4));
    person.extend(clip(6900, |k| {
        area(10.0 + (k / 3.0).floor() % 2.0, 10.0, 2, 4)
    }));
    let slots = hits(&play(5, &[(200, person)]));
    assert_eq!(slots.len(), 5);
    assert!(slots.iter().all(|slot| hit_cells(slot).is_empty()));
}

/// Without a chain these are short tracks that stay in one place.
#[test]
fn walkers_who_are_seen_now_and_then_teach_nothing() {
    for speed in [0.3, 0.5, 0.8, 1.2] {
        for seen in 3..=6 {
            let walker = blinking_walker(speed, seen, 0);
            assert_teaches_nothing(&format!("{seen} of 10, {speed}"), 8, &walker);
        }
    }
}

#[test]
fn walkers_who_are_missed_at_random_teach_nothing() {
    let mut dice = Dice::new(1);
    for (speed, seen) in [(0.33, 6), (0.5, 3), (0.8, 4)] {
        let mut slots = Vec::new();
        for _ in 0..3 {
            let mut walk = || {
                let phase = usize::try_from(dice.roll(10)).unwrap();
                blinking_walker(speed, seen, phase)
            };
            slots.extend(hits(&spread(8, &mut walk)));
        }
        let learned = learned_from(&slots, &SEVEN_HOURS, 3);
        assert!(learned.is_empty(), "{seen} of 10, {speed}: {learned:?}");
    }
}

/// Row of posts: cells that are seen and hidden.
const POSTS: [(u8, u8); 10] = [
    (1, 1),
    (2, 1),
    (3, 1),
    (2, 2),
    (3, 2),
    (4, 2),
    (3, 3),
    (4, 3),
    (5, 3),
    (3, 4),
];

/// In a fixed rhythm everybody appears at the same places, as behind a fence.
#[test]
fn people_behind_a_row_of_posts_teach_nothing() {
    for posts in POSTS {
        for speed in [0.2, 0.3, 0.5] {
            // Lost for over 3 s: residual risk 3, kept as a `gap_` test.
            if (posts, speed) != ((3, 4), 0.2) {
                let person = behind_posts((2, 4), posts, speed);
                assert_teaches_nothing(&format!("{posts:?}, {speed}"), 5, &person);
            }
        }
    }
}

/// Somebody who is wider than a post is in the next gap before he has left this
/// one.
#[test]
fn wide_people_behind_a_row_of_posts_teach_nothing() {
    for (posts, speed) in POSTS.into_iter().zip([0.3, 0.5, 0.2].into_iter().cycle()) {
        for size in [(3, 5), (4, 7)] {
            let person = behind_posts(size, posts, speed);
            assert_teaches_nothing(&format!("{size:?}, {posts:?}, {speed}"), 5, &person);
        }
    }
}

const CAMERAS: [Camera; 4] = [
    (2.5, 15.0, 140.0),
    (2.5, 15.0, 200.0),
    (3.0, 25.0, 160.0),
    (3.0, 10.0, 280.0),
];

#[test]
fn people_who_come_the_whole_way_teach_nothing() {
    let mut dice = Dice::new(7);
    for camera in CAMERAS {
        let slots: Vec<_> = (0..4)
            .flat_map(|_| hits(&spread(4, || approach(&mut dice, camera, 4.0, 18.0))))
            .collect();
        let learned = learned_from(&slots, &SEVEN_HOURS, 3);
        assert!(learned.is_empty(), "{camera:?}: {learned:?}");
        let next = approach(&mut dice, camera, 4.0, 18.0);
        assert!(!is_hidden(&learned, &next));
    }
}

/// Residual risk 3: whoever is seen only where the centre moves less than 4
/// cells is taken for a plant. It needs more than one day of it.
#[test]
fn gap_a_short_visible_stretch_can_be_learned() {
    let tiny = clip(40, |k| {
        let more = i32::from(k >= 20.0);
        area(15.0, 8.0 + k / 40.0, 1 + more, 3 + more)
    });
    let works = clip(300, |k| area(12.0 + (k / 5.0).floor() % 2.0, 10.0, 2, 4));
    let gap = clip(16, |k| area(14.0 + k / 5.0, 10.0, 2, 4));
    for (name, person) in [
        ("far away", tiny),
        ("works in one place", works),
        ("gap", gap),
    ] {
        let slots = hits(&spread(4, || person.clone()));
        let one_day: Vec<u32> = (0..16).collect();
        let once = learned_from(&slots, &one_day, 12);
        assert!(once.is_empty() && !is_hidden(&once, &person), "{name}");
        assert!(
            is_hidden(&learned_from(&slots, &SEVEN_HOURS, 3), &person),
            "{name}"
        );
    }
}

/// Somebody else each time: width, height, speed and direction.
fn anybody_behind_posts(dice: &mut Dice, posts: (u8, u8)) -> Clip {
    let width = 2 + i32::from(dice.roll(3) > 0) + i32::from(dice.roll(3) > 1);
    let height = 4 + i32::from(dice.roll(2) > 0) + i32::from(dice.roll(2) > 0);
    let mut clip = behind_posts((width, height), posts, between(dice, 0.2, 0.7));
    if dice.roll(2) == 0 {
        clip.reverse();
    }
    clip
}

/// Residual risk 3: a chain does not reach over more than 4 hidden cells. It
/// takes people who are all alike.
#[test]
fn gap_a_row_of_wide_posts_can_be_learned_from_equal_people() {
    let posts = (3, 5);
    let person = behind_posts((3, 5), posts, 0.3);
    assert!(is_hidden(&traffic(&spread(5, || person.clone())), &person));

    // Hidden for over 3 s by a narrower post.
    let slow = behind_posts((2, 5), (3, 4), 0.2);
    assert!(is_hidden(&traffic(&spread(5, || slow.clone())), &slow));

    let mut dice = Dice::new(9);
    let slots: Vec<_> = (0..9)
        .flat_map(|_| hits(&spread(5, || anybody_behind_posts(&mut dice, posts))))
        .collect();
    let learned = learned_from(&slots, &SEVEN_HOURS, 3);
    let next = (0..24).map(|_| anybody_behind_posts(&mut dice, posts));
    assert_eq!(next.filter(|clip| is_hidden(&learned, clip)).count(), 0);
}

/// Residual risk 3: a chain bridges 3 s. Somebody faint and slow who is seen for
/// 1 s and lost for over 3 s, again and again, teaches his path if 8 of them
/// come in a slot.
#[test]
fn gap_slow_people_who_are_lost_for_over_3_s_can_be_learned() {
    let mut dice = Dice::new(9);
    let mut hidden = |speed: f64, times: usize| {
        let mut walk = || {
            let phase = dice.roll(22) as usize;
            let mut frames = clip((32.0 / speed) as usize, |k| area(speed * k, 8.0, 2, 5));
            for (k, cells) in frames.iter_mut().enumerate() {
                if (k + phase) % 22 >= 5 {
                    *cells = QUIET;
                }
            }
            frames
        };
        let slots: Vec<_> = (0..6)
            .flat_map(|_| hits(&spread(times, &mut walk)))
            .collect();
        let learned = learned_from(&slots, &SEVEN_HOURS, 3);
        (0..20).filter(|_| is_hidden(&learned, &walk())).count()
    };
    assert!(hidden(0.2, 8) > 0);
    assert_eq!(hidden(0.2, 4), 0);
    assert_eq!(hidden(0.3, 8), 0);
}
