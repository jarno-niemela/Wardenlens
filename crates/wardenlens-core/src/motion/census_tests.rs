//! The census of the texture (ADR 0019 section 2): each number of the rule from
//! both sides, what each order does, which light it ignores, and what it misses.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::constants::{SETTLING_RATE, STEADY_RATE};
use super::eyes::{Camera, Eye, NOTHING, near_the_limits};
use super::scene::{Dice, Picture, block};
use super::*;

/// The pixels that move in `now` if the background is `before`.
fn moving(before: &Picture, now: &Picture) -> Vec<(usize, usize)> {
    let mut eye = Eye::<Census>::new();
    eye.see(before, Order::Start);
    eye.see(now, Order::Steady);
    places(&eye.method.moves)
}

fn places(moves: &[bool]) -> Vec<(usize, usize)> {
    let of = |(at, _)| (at % 320, at / 320);
    let all = moves.iter().enumerate();
    all.filter(|&(_, &moves)| moves).map(of).collect()
}

/// Two levels side by side or above each other. The place that is returned with it
/// has the first one, and 3 of its neighbours have the second one.
fn halves([own, near]: [u8; 2], is_upright: bool) -> (Picture, (usize, usize)) {
    let mut picture = Picture::flat(own);
    if is_upright {
        picture.fill(160, 0, 160, 240, near);
        (picture, (158, 100))
    } else {
        picture.fill(0, 0, 320, 120, near);
        (picture, (100, 121))
    }
}

/// A neighbour is similar to a pixel of level `c` up to `6 + 0.04 c` levels.
#[test]
fn a_neighbour_counts_if_it_leaves_the_band_by_more_than_the_band() {
    for (before, now, is_moving) in [
        // The band is 10 at level 100, 6 at 0 and 14 at 200.
        ([100, 100], [100, 110], false),
        ([100, 100], [100, 111], true),
        ([100, 100], [100, 90], false),
        ([100, 100], [100, 89], true),
        ([0, 0], [0, 6], false),
        ([0, 0], [0, 7], true),
        ([200, 200], [200, 214], false),
        ([200, 200], [200, 215], true),
        ([200, 200], [200, 186], false),
        ([200, 200], [200, 185], true),
        // The pixel changes and its neighbours do not.
        ([100, 100], [111, 100], true),
        ([100, 100], [110, 100], false),
        // Back into the band, but not by more than the band.
        ([100, 111], [100, 101], false),
        ([100, 111], [100, 100], true),
        ([100, 89], [100, 99], false),
        ([100, 89], [100, 100], true),
        // From brighter to darker.
        ([100, 120], [100, 80], true),
        ([100, 80], [100, 120], true),
        // Still brighter or darker, by whatever amount.
        ([100, 111], [100, 250], false),
        ([100, 89], [100, 0], false),
        // Darker as a whole, with the same texture.
        ([100, 150], [40, 90], false),
        // Each picture has the band of its own pixel: 9 levels are similar at
        // level 100 and brighter at 0.
        ([100, 109], [0, 20], true),
        ([0, 9], [100, 120], false),
        // For the size of the change the band of the current one counts.
        ([0, 9], [100, 100], false),
        ([100, 109], [0, 15], false),
        ([100, 109], [0, 16], true),
    ] {
        for is_upright in [true, false] {
            let (old_picture, _) = halves(before, is_upright);
            let (new_picture, place) = halves(now, is_upright);
            let is_seen = moving(&old_picture, &new_picture).contains(&place);
            assert_eq!(is_seen, is_moving, "{before:?} {now:?} {is_upright}");
        }
    }
}

const PLACE: (usize, usize) = (100, 100);

/// Flat, with a bright spot at each distance from [`PLACE`]. The 3x3 mean makes
/// each spot 3x3 pixels large.
fn spots(distances: &[(isize, isize)]) -> Picture {
    let mut picture = Picture::flat(100);
    for &(x, y) in distances {
        let (x, y) = (PLACE.0.strict_add_signed(x), PLACE.1.strict_add_signed(y));
        picture.fill(x, y, 1, 1, 255);
    }
    picture
}

#[test]
fn a_pixel_moves_if_two_of_its_eight_neighbours_do() {
    let around = [-1, 0, 1].map(|y| [-1, 0, 1].map(|x| (x, y)));
    let around: Vec<_> = around
        .into_iter()
        .flatten()
        .filter(|&at| at != (0, 0))
        .collect();
    let flat = Picture::flat(100);
    let moves = |spots_at: &[(isize, isize)]| moving(&flat, &spots(spots_at)).contains(&PLACE);
    for (n, &(x, y)) in around.iter().enumerate() {
        assert!(!moves(&[(3 * x, 3 * y)]), "only {x},{y}");
        let (other_x, other_y) = around[(n + 1) % 8];
        // A spot reaches one pixel further, so it covers distances 2 to 4 for 3.
        for (distance, is_moving) in [(3, true), (4, true), (5, false)] {
            let two = [(distance * x, distance * y), (3 * other_x, 3 * other_y)];
            assert_eq!(moves(&two), is_moving, "{two:?}");
        }
    }
}

/// Every pixel has another texture than before, but at the border 3 pixels lack
/// neighbours.
#[test]
fn all_but_the_3_pixels_at_the_border_can_move() {
    let mut stripes = Picture::flat(0);
    for x in (0..320).step_by(6) {
        stripes.fill(x, 0, 3, 240, 255);
    }
    let inner: Vec<_> = (3..237)
        .flat_map(|y| (3..317).map(move |x| (x, y)))
        .collect();
    assert_eq!(moving(&Picture::flat(100), &stripes), inner);
    assert_eq!(moving(&stripes, &Picture::flat(100)), inner);
    assert_eq!(moving(&stripes, &stripes), []);
}

/// The rule as ADR 0019 writes it down.
fn by_the_book(now: &[f32], before: &[f32]) -> Vec<bool> {
    let digit = |picture: &[f32], at: usize, near: usize| {
        let (contrast, band) = (picture[near] - picture[at], 6.0 + 0.04 * picture[at]);
        let digit = i8::from(contrast > band) - i8::from(contrast < -band);
        (digit, contrast, band)
    };
    let differs = |at: usize, near: usize| {
        let (digit_now, contrast, band) = digit(now, at, near);
        let (digit_before, contrast_before, _) = digit(before, at, near);
        digit_now != digit_before && (contrast - contrast_before).abs() > band
    };
    let near = |at: usize| {
        let lines = [at - 3 * 320, at, at + 3 * 320];
        lines.into_iter().flat_map(|at| [at - 3, at, at + 3])
    };
    let moves = |at: usize| {
        near(at)
            .filter(|&near| near != at && differs(at, near))
            .count()
            >= 2
    };
    let is_inner = |at: usize| (3..317).contains(&(at % 320)) && (3..237).contains(&(at / 320));
    (0..320 * 240).map(|at| is_inner(at) && moves(at)).collect()
}

/// How many pixels move in each cell.
fn counts(moves: &[bool]) -> [u32; 768] {
    let mut counts = [0; 768];
    for (x, y) in places(moves) {
        counts[y / 10 * 32 + x / 10] += 1;
    }
    counts
}

#[test]
fn random_pictures_and_orders_give_the_cells_of_the_rule() {
    let mut dice = Dice::new(852);
    let mut eye = Eye::<Census>::new();
    let (mut background, mut last) = (Vec::new(), Vec::new());
    let (mut seen, mut at_the_limit) = ([0; 4], [0; 2]);
    let orders = [Order::Start, Order::Reseed, Order::Settle, Order::Steady];
    let mut still = near_the_limits(&mut dice);
    for frame in 0..32 {
        // Every fourth frame has another picture, the rest something new in it.
        if frame % 4 == 0 {
            still = near_the_limits(&mut dice);
        }
        let mut picture = still.clone();
        for _ in 0..40 {
            let [x, y] = [320, 240].map(|end| usize::try_from(dice.roll(end)).unwrap());
            let level = u8::try_from(80 + dice.roll(41)).unwrap();
            picture.fill(x, y, 4, 4, level);
        }
        let order = if frame == 0 {
            0
        } else {
            [0, 1, 1, 2, 2, 2, 3, 3][usize::try_from(dice.roll(8)).unwrap()]
        };
        let cells = eye.see(&picture, orders[order]);
        let now = eye.smooth.levels().to_vec();
        match orders[order] {
            Order::Start => background.clone_from(&now),
            Order::Reseed => background = last,
            Order::Settle | Order::Steady => {}
        }
        let moves = by_the_book(&now, &background);
        assert_eq!(*eye.method.moves, *moves, "{frame} {order}");
        let counts = counts(&moves);
        let active = Cell::all().zip(counts).filter(|&(_, count)| count >= 20);
        let expected: CellSet = active.map(|(cell, _)| cell).collect();
        assert_eq!(cells, expected, "{frame} {order}");
        let rate = if order == 3 { 0.03 } else { 0.2 };
        for (level, now) in background.iter_mut().zip(&now) {
            *level += rate * (now - *level);
        }
        last = now;
        seen[order] += cells.len();
        for (seen, limit) in at_the_limit.iter_mut().zip([19, 20]) {
            *seen += counts.iter().filter(|&&count| count == limit).count();
        }
    }
    let [start, compared @ ..] = seen;
    assert_eq!(start, 0);
    assert!(compared.iter().all(|&cells| cells > 100), "{seen:?}");
    assert!(
        at_the_limit.iter().all(|&cells| cells > 10),
        "{at_the_limit:?}"
    );
}

/// Half of the picture is 13 levels brighter. That is out of the band of 10 until
/// the background has taken over enough of it.
#[test]
fn the_background_takes_over_the_share_of_the_rate() {
    let (now, place) = halves([100, 113], true);
    // After n frames the background lacks 13 * 0.97^n of the contrast, and that must
    // be over 10: 13 * 0.97^8 > 10 > 13 * 0.97^9, and 13 * 0.8 > 10 > 13 * 0.8^2.
    for (order, rate, frames) in [
        (Order::Steady, STEADY_RATE, 9),
        (Order::Settle, SETTLING_RATE, 2),
    ] {
        let mut eye = Eye::<Census>::new();
        eye.see(&Picture::flat(100), Order::Start);
        let is_seen = |_: &usize| {
            eye.see(&now, order);
            places(&eye.method.moves).contains(&place)
        };
        assert_eq!((0..15).take_while(is_seen).count(), frames, "{rate}");
    }
}

/// After a light step only its picture counts, not the one learned before it.
#[test]
fn a_reseed_is_a_start_with_the_picture_of_the_light_step() {
    let mut dice = Dice::new(3);
    let (mut eye, mut fresh) = (Eye::<Census>::new(), Eye::<Census>::new());
    eye.see(&near_the_limits(&mut dice), Order::Start);
    eye.see(&near_the_limits(&mut dice), Order::Steady);
    let step = near_the_limits(&mut dice);
    eye.see(&step, Order::Steady);
    fresh.see(&step, Order::Start);
    let mut moved = 0;
    for order in [Order::Reseed, Order::Settle, Order::Steady] {
        let picture = near_the_limits(&mut dice);
        let cells = eye.see(&picture, order);
        // The new one has the picture of the step already.
        let same = if order == Order::Reseed {
            Order::Settle
        } else {
            order
        };
        assert_eq!(cells, fresh.see(&picture, same), "{order:?}");
        moved += cells.len();
    }
    assert!(moved > 100, "{moved}");
}

/// Another texture everywhere, in blocks of 5 pixels.
fn other_view() -> Picture {
    let (mut picture, mut dice) = (Picture::flat(0), Dice::new(7));
    for y in (0..240).step_by(5) {
        for x in (0..320).step_by(5) {
            picture.fill(x, y, 5, 5, u8::try_from(dice.roll(256)).unwrap());
        }
    }
    picture
}

/// Whoever switched the lamp on is seen in the first frame after it.
#[test]
fn somebody_is_seen_in_the_first_frame_after_a_light_step() {
    for (chroma, cause) in [(128, StepCause::Brightness), (140, StepCause::ModeChange)] {
        let after = other_view().with_chroma(chroma);
        let mut camera = Camera::<Census>::at(&Picture::wall());
        assert_eq!(camera.see(&after), Err(Some(cause)));
        assert_eq!(camera.see(&after), Ok(NOTHING), "{cause:?}");
        let mut person = after.clone();
        person.fill(240, 50, 30, 60, 160);
        let cells = camera.see(&person).unwrap();
        let here = block(24, 5, 3, 6);
        assert_eq!(cells.count_in(&here), 18, "{cause:?}");
        assert!(cells.iter().all(|cell| here.grown().contains(cell)));
    }
}

/// The picture before a gap or restart is not compared.
#[test]
fn a_gap_or_restart_forgets_the_background() {
    for is_gap in [true, false] {
        let mut camera = Camera::<Census>::at(&Picture::wall());
        if is_gap {
            camera.ms += 801;
        } else {
            camera.detector.restart();
        }
        for _ in 0..25 {
            assert_eq!(camera.see(&other_view()), Err(None));
        }
        assert_eq!(camera.see(&other_view()), Ok(NOTHING));
        assert_eq!(camera.starts, [0; 3]);
        assert_ne!(camera.see(&Picture::wall()), Ok(NOTHING));
    }
}

/// Something small jumps about. Low wants 4 cells, medium 2 and high 1.
#[test]
fn each_sensitivity_starts_an_event_from_its_own_size() {
    for (cells, starts) in [
        (1_u8, [0, 0, 1]),
        (2, [0, 1, 1]),
        (3, [0, 1, 1]),
        (4, [1, 1, 1]),
    ] {
        let mut camera = Camera::<Census>::at(&Picture::wall());
        for frame in 0..6 {
            let (column, row) = (2 + 5 * frame, 4 + 2 * frame);
            let mut picture = Picture::wall();
            // It marks the 4 pixels around it too, so it keeps away from the edge of
            // its cells.
            let [x, y] = [column, row].map(|cell| usize::from(cell) * 10 + 3);
            picture.fill(x, y, usize::from(cells) * 10 - 6, 4, 240);
            let here = block(column, row, cells, 1);
            assert_eq!(camera.see(&picture), Ok(here), "{cells} {frame}");
        }
        assert_eq!(camera.starts, starts, "{cells}");
    }
}

/// The brightness of `wall` in percent, from the column. It ends at white.
fn lit(wall: &Picture, percent: impl Fn(usize) -> usize) -> Picture {
    let level = |x: usize, y: usize| usize::from(wall.frame().luma()[y * 320 + x]);
    Picture::painted(|x, y| ((level(x, y) * percent(x) + 50) / 100).min(255))
}

/// Light that is gone by so many percent at the left side, by less and less to the
/// right, and not at all at the right side.
fn shadow(percent: usize) -> Picture {
    lit(&Picture::wall(), |x| 100 - percent * (320 - x) / 320)
}

/// How many cells the pictures have in all after a warm-up in front of the first
/// one, and the events that start. None of them may be a light step: that has no
/// cells, although nearly all were active.
fn watch<M: Method + Default>(pictures: &[Picture]) -> (u32, [u32; 3]) {
    let mut camera = Camera::<M>::at(&pictures[0]);
    let cells = |picture| camera.see(picture).unwrap().len();
    (pictures.iter().map(cells).sum(), camera.starts)
}

const CALM: (u32, [u32; 3]) = (0, [0; 3]);

/// The whole picture gets brighter or darker, at once or bit by bit.
#[test]
fn even_and_gradual_changes_of_brightness_are_no_movement() {
    let wall = Picture::wall();
    let at_once = [0, -80, 124, 0, 60, -60].map(|change| wall.brighter(change));
    let drift = (0..25).map(|n| wall.brighter(5 * n - 60));
    // As a lamp or the exposure does it.
    let factor = [100, 190, 100, 50].map(|percent| lit(&wall, |_| percent));
    let pictures: Vec<_> = at_once.into_iter().chain(drift).chain(factor).collect();
    assert_eq!(watch::<Census>(&pictures), CALM);
}

/// No movement for the census, but for the average, which has an event at every
/// sensitivity.
fn only_the_average_sees(pictures: &[Picture]) {
    assert_eq!(watch::<Census>(pictures), CALM);
    let (cells, starts) = watch::<Average>(pictures);
    assert!(cells > 0 && starts == [1; 3], "{cells} {starts:?}");
}

/// Its strength: light that changes on one side only, by less and less across the
/// picture. It is no light step for either method.
#[test]
fn a_cloud_over_one_side_is_no_movement_unlike_for_the_average() {
    let cloud: Vec<_> = (0..15).map(|n| shadow(3 * n)).collect();
    only_the_average_sees(&cloud);
}

#[test]
fn a_lamp_at_one_side_is_no_movement_unlike_for_the_average() {
    only_the_average_sees(&[30, 0, 0, 0, 0].map(shadow));
}

/// The other side of that: where it gets so dark that the texture is lost in the
/// band, it looks like something that covers it.
#[test]
fn a_shadow_that_swallows_the_texture_is_movement() {
    for (percent, starts) in [(50, [0; 3]), (80, [1; 3])] {
        let pictures = [0, percent, percent, percent, percent].map(shadow);
        assert_eq!(watch::<Census>(&pictures).1, starts, "{percent}");
    }
}

/// The same where it gets white: on a bright wall (140 to 191) long before twice the
/// brightness.
#[test]
fn a_light_that_makes_the_wall_white_is_movement() {
    let wall = Picture::wall().brighter(60);
    for (percent, starts) in [(20, [0; 3]), (80, [1; 3])] {
        let lamp = |percent| lit(&wall, |x| 100 + percent * (320 - x) / 320);
        let pictures = [0, percent, percent, percent, percent].map(lamp);
        assert_eq!(watch::<Census>(&pictures).1, starts, "{percent}");
    }
}

/// Somebody in an even coat, 24x60 pixels and `contrast` levels darker than a wall
/// of the level `wall`, who walks 8 pixels per frame. The edge gets darker over
/// `soft` pixels.
fn coat(wall: usize, contrast: usize, soft: usize, frame: usize) -> Picture {
    let left = 60 + 8 * frame;
    Picture::painted(|x, y| {
        // Pixels to the nearest edge, counted from 1 inside.
        let [from_left, from_right] = [(x + 1).saturating_sub(left), (left + 24).saturating_sub(x)];
        let [from_top, from_bottom] = [(y + 1).saturating_sub(90), 150_usize.saturating_sub(y)];
        let depth = from_left.min(from_right).min(from_top).min(from_bottom);
        wall - (contrast * depth.min(soft) + soft / 2) / soft
    })
}

/// Its known weakness: an even coat on an even wall. Only the outline has texture,
/// and there the brightness must change by more than the band, `6 + 0.04 * wall`,
/// within 3 pixels. So the limit is higher on a bright wall and for a soft outline.
#[test]
fn it_misses_a_coat_whose_outline_stays_in_the_band() {
    for (wall, soft, missed, seen) in [
        (60, 1, 8, 9),
        (160, 1, 12, 13),
        (220, 1, 14, 15),
        (160, 4, 16, 20),
        (160, 8, 28, 32),
    ] {
        for (contrast, is_seen) in [(missed, false), (seen, true)] {
            let mut eye = Eye::<Census>::new();
            eye.see(&coat(wall, 0, soft, 0), Order::Start);
            for frame in 0..3 {
                let cells = eye.see(&coat(wall, contrast, soft, frame), Order::Steady);
                assert_eq!(!cells.is_empty(), is_seen, "{wall} {soft} {contrast}");
            }
        }
    }
}

/// The same person in the same pictures, beside the average. No sensitivity helps
/// the census.
#[test]
fn a_faint_person_is_an_event_for_the_average_and_none_for_the_census() {
    // Pixels over which the outline gets darker, and levels from the wall.
    for (soft, contrast) in [(1, 12), (4, 16)] {
        let walk = (0..4).map(|frame| coat(160, contrast, soft, frame));
        let pictures: Vec<_> = [coat(160, 0, soft, 0)].into_iter().chain(walk).collect();
        only_the_average_sees(&pictures);
    }
}

/// Whoever stops is marked until the background has taken over so much of the
/// contrast that the rest is in the band. A coat that stands out a lot from a dark
/// wall is a texture for the background too after a few frames. Only if it stands out
/// clearly is that sooner than with the average.
#[test]
fn whoever_stops_is_marked_for_a_shorter_time_than_by_the_average_if_they_stand_out() {
    fn marked<M: Method + Default>(wall: u8, coat: u8) -> usize {
        let mut picture = Picture::flat(wall);
        let mut eye = Eye::<M>::new();
        eye.see(&picture, Order::Start);
        picture.fill(100, 90, 24, 60, coat);
        let is_marked = |_: &usize| !eye.see(&picture, Order::Steady).is_empty();
        (0..30).take_while(is_marked).count()
    }
    for (wall, coat, census, average) in [
        (20, 250, 4, 30),
        (160, 20, 10, 30),
        // Hardly any contrast.
        (20, 32, 17, 6),
        (60, 75, 17, 14),
    ] {
        assert_eq!(marked::<Census>(wall, coat), census, "{wall} {coat}");
        assert_eq!(marked::<Average>(wall, coat), average, "{wall} {coat}");
    }
}

/// Two planes, which stay the same ones whatever is seen.
#[test]
fn its_memory_is_allocated_once() {
    let planes = |eye: &Eye<Census>| {
        let Census { background, moves } = &eye.method;
        (
            background.as_ptr(),
            background.len(),
            moves.as_ptr(),
            moves.len(),
        )
    };
    let (mut eye, mut dice) = (Eye::<Census>::new(), Dice::new(5));
    let first = planes(&eye);
    assert_eq!((first.1, first.3), (320 * 240, 320 * 240));
    for order in [Order::Start, Order::Settle, Order::Reseed, Order::Steady] {
        eye.see(&near_the_limits(&mut dice), order);
        assert_eq!(planes(&eye), first, "{order:?}");
    }
}

#[test]
fn debug_shows_no_picture() {
    assert_eq!(format!("{:?}", Census::default()), "Census { .. }");
}
