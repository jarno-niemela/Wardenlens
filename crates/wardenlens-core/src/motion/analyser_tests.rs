//! Synthetic pictures through the whole analyser.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::sync::LazyLock;

use proptest::prelude::*;

use super::scene::{Dice, Picture, block, union};
use super::*;
use crate::time::{DurationMs, MonoMs};

/// What a report said, without the borrow.
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Warm,
    Step(StepCause, u32),
    Valid(CellSet, Settling),
}

type Settling = bool;

/// Something that happens to a camera between two frames.
type Change<T> = fn(&mut Camera) -> T;

/// An analyser fed at 5 frames per second.
#[derive(Clone)]
struct Camera {
    analyser: MotionAnalyser,
    media: u64,
    arrival: u64,
}

impl Camera {
    fn new() -> Self {
        Self {
            analyser: MotionAnalyser::new(),
            media: 0,
            arrival: 70_000,
        }
    }

    /// A camera that looks at a flat picture of level 100 and is past the
    /// warm-up.
    fn steady() -> Self {
        static STEADY: LazyLock<Camera> = LazyLock::new(|| {
            let mut camera = Camera::new();
            for _ in 0..25 {
                assert_eq!(camera.see(&Picture::flat(100)), Seen::Warm);
            }
            camera
        });
        STEADY.clone()
    }

    fn report(&mut self, picture: &Picture) -> Report<'_> {
        self.media += 200;
        self.arrival += 200;
        let time = FrameTime {
            media: DurationMs::from_millis(self.media),
            arrival: MonoMs::from_millis(self.arrival),
        };
        self.analyser.push(picture.frame(), time)
    }

    fn see(&mut self, picture: &Picture) -> Seen {
        match self.report(picture).activity {
            Activity::WarmingUp => Seen::Warm,
            Activity::LightStep(step) => Seen::Step(step.cause, step.changed.len()),
            Activity::Valid(frame) => Seen::Valid(*frame.cells(), frame.is_settling()),
        }
    }

    fn see_times(&mut self, picture: &Picture, times: usize) -> Vec<Seen> {
        (0..times).map(|_| self.see(picture)).collect()
    }
}

fn calm(settling: Settling) -> Seen {
    Seen::Valid(CellSet::default(), settling)
}

/// Flat grey with `cells` of its cells changed, half of them brighter and half
/// darker, so that the median stays 0.
fn changed_cells(cells: u8) -> (Picture, CellSet) {
    let half = cells / 2;
    let up = union(&[
        block(0, 0, 32, half / 32),
        block(0, half / 32, half % 32, 1),
    ]);
    let down = union(&[
        block(0, 23, 32, 1),
        block(0, 23 - (half - 32) / 32, 32, (half - 32) / 32),
        block(0, 22 - (half - 32) / 32, (half - 32) % 32, 1),
    ]);
    // An odd cell stands alone, where its neighbours stay below 20 pixels.
    let odd = block(16, 12, cells % 2, 1);
    paint(&up, &down, &odd)
}

fn paint(up: &CellSet, down: &CellSet, odd: &CellSet) -> (Picture, CellSet) {
    let mut picture = Picture::flat(100);
    picture.fill_cells(up, 140);
    picture.fill_cells(down, 60);
    picture.fill_cells(odd, 140);
    (picture, union(&[*up, *down, *odd]))
}

#[test]
fn a_start_gives_25_frames_without_a_result() {
    let mut camera = Camera::new();
    let mut moving = Picture::flat(100);
    for x in 0..25 {
        moving = Picture::flat(100);
        moving.fill(x * 12, 100, 30, 40, 200);
        assert_eq!(camera.see(&moving), Seen::Warm, "frame {x}");
    }
    assert!(matches!(camera.see(&moving), Seen::Valid(_, false)));
}

#[test]
fn a_still_picture_with_noise_has_no_active_cell() {
    let (wall, mut dice) = (Picture::wall(), Dice::new(1));
    let mut camera = Camera::new();
    for _ in 0..25 {
        camera.see(&wall.noisy(&mut dice));
    }
    for _ in 0..15 {
        assert_eq!(camera.see(&wall.noisy(&mut dice)), calm(false));
    }
}

#[test]
fn a_moving_square_activates_the_cells_it_covers() {
    let mut camera = Camera::steady();
    for step in 0..20_u8 {
        let x = usize::from(step) * 13;
        let mut picture = Picture::flat(100);
        picture.fill(x, 95, 40, 40, 200);
        let Seen::Valid(cells, false) = camera.see(&picture) else {
            panic!("no result at {step}");
        };
        let first = u8::try_from(x / 10).unwrap();
        let last = u8::try_from((x + 39) / 10).unwrap();
        // Every cell it covers wholly, and at most one cell around them.
        let whole = block(
            u8::try_from(x.div_ceil(10)).unwrap(),
            10,
            u8::try_from((x + 40) / 10 - x.div_ceil(10)).unwrap(),
            3,
        );
        let around = block(first, 9, last - first + 1, 5).grown();
        assert!(whole.iter().all(|cell| cells.contains(cell)), "{step}");
        assert!(cells.iter().all(|cell| around.contains(cell)), "{step}");
    }
}

#[test]
fn an_even_change_of_brightness_has_no_active_cell() {
    for level in [40, 89, 111, 200] {
        assert_eq!(
            Camera::steady().see(&Picture::flat(level)),
            calm(false),
            "{level}"
        );
    }
}

#[test]
fn a_change_is_wide_above_115_cells_and_then_has_no_blobs() {
    for (count, is_wide) in [(114, false), (115, false), (116, true)] {
        let (picture, cells) = changed_cells(count);
        let mut camera = Camera::steady();
        let Activity::Valid(frame) = camera.report(&picture).activity else {
            panic!("no result for {count}");
        };
        assert_eq!(*frame.cells(), cells);
        assert_eq!(frame.cells().len(), u32::from(count));
        assert_eq!(frame.is_wide_change(), is_wide, "{count}");
        assert_eq!(frame.blobs().is_empty(), is_wide, "{count}");
    }
}

#[test]
fn a_change_of_more_than_half_of_the_picture_is_a_light_step() {
    // 6 rows brighter and 6 darker: 384 cells. One more stands alone.
    let (up, down) = (block(0, 0, 32, 6), block(0, 18, 32, 6));
    let (half, cells) = paint(&up, &down, &CellSet::default());
    assert_eq!(cells.len(), 384);
    let mut camera = Camera::steady();
    assert_eq!(camera.see(&half), Seen::Valid(cells, false));

    let (more, _) = paint(&up, &down, &block(16, 12, 1, 1));
    let mut camera = Camera::steady();
    assert_eq!(camera.see(&more), Seen::Step(StepCause::Brightness, 385));
    // The frame is the new background, which settles for 15 frames.
    assert_eq!(camera.see_times(&more, 15), vec![calm(true); 15]);
    assert_eq!(camera.see(&more), calm(false));
}

#[test]
fn movement_is_reported_while_the_background_settles() {
    let (up, down) = (block(0, 0, 32, 7), block(0, 17, 32, 7));
    let (lit, _) = paint(&up, &down, &CellSet::default());
    let mut camera = Camera::steady();
    assert!(matches!(camera.see(&lit), Seen::Step(..)));
    let mut person = lit.clone();
    person.fill_cells(&block(10, 10, 2, 4), 200);
    assert_eq!(camera.see(&person), Seen::Valid(block(10, 10, 2, 4), true));
}

#[test]
fn a_light_step_while_settling_starts_the_15_frames_again() {
    let (up, down) = (block(0, 0, 32, 7), block(0, 17, 32, 7));
    let (lit, _) = paint(&up, &down, &CellSet::default());
    let mut camera = Camera::steady();
    assert!(matches!(camera.see(&lit), Seen::Step(..)));
    assert_eq!(camera.see_times(&lit, 14), vec![calm(true); 14]);
    let dark = Picture::flat(100);
    assert!(matches!(camera.see(&dark), Seen::Step(..)));
    assert_eq!(camera.see_times(&dark, 15), vec![calm(true); 15]);
    assert_eq!(camera.see(&dark), calm(false));
}

#[test]
fn the_background_adapts_faster_while_it_settles() {
    // 13 levels fall to 10 in 9 frames at 0.03 and in 2 at 0.2.
    let mut faint = Picture::flat(100);
    faint.fill_cells(&block(5, 5, 3, 3), 113);
    let active = |seen: Vec<Seen>| {
        seen.iter()
            .take_while(|seen| matches!(seen, Seen::Valid(cells, _) if !cells.is_empty()))
            .count()
    };
    assert_eq!(active(Camera::steady().see_times(&faint, 12)), 9);

    let mut camera = Camera::steady();
    let day = Picture::flat(100).with_chroma(140);
    assert!(matches!(camera.see(&day), Seen::Step(..)));
    assert_eq!(
        active(camera.see_times(&faint.with_chroma(140), 12)),
        2,
        "after a step"
    );
}

#[test]
fn a_mode_change_is_a_light_step_even_without_a_change_of_brightness() {
    let (night, day) = (
        Picture::flat(100),
        Picture::flat(100).with_chroma_distance(76_800),
    );
    let between = Picture::flat(100).with_chroma_distance(60_000);
    let mut camera = Camera::steady();
    let mut shows = |picture: &Picture| {
        let report = camera.report(picture);
        let step = match report.activity {
            Activity::LightStep(step) => Some(step.cause),
            _ => None,
        };
        (report.mode, step)
    };
    let change = Some(StepCause::ModeChange);
    assert_eq!(shows(&between), (Mode::Infrared, None));
    assert_eq!(shows(&day), (Mode::Day, change));
    assert_eq!(shows(&between), (Mode::Day, None));
    assert_eq!(shows(&day), (Mode::Day, None));
    assert_eq!(shows(&night), (Mode::Infrared, change));
}

#[test]
fn a_mode_change_names_itself_when_the_brightness_changes_too() {
    let (up, down) = (block(0, 0, 32, 7), block(0, 17, 32, 7));
    let (lit, _) = paint(&up, &down, &CellSet::default());
    let mut camera = Camera::steady();
    let seen = camera.see(&lit.with_chroma(140));
    assert_eq!(seen, Seen::Step(StepCause::ModeChange, 448));
}

#[test]
fn a_mode_change_replaces_the_background() {
    let mut camera = Camera::steady();
    let mut day = Picture::flat(100).with_chroma(140);
    day.fill_cells(&block(5, 5, 4, 4), 200);
    assert_eq!(camera.see(&day), Seen::Step(StepCause::ModeChange, 16));
    assert_eq!(camera.see_times(&day, 15), vec![calm(true); 15]);
}

#[test]
fn the_mode_is_kept_over_a_gap() {
    let between = Picture::flat(100).with_chroma_distance(60_000);
    let mut camera = Camera::steady();
    camera.arrival += 5000;
    let report = camera.report(&between);
    assert_eq!(report.activity, Activity::WarmingUp);
    assert_eq!(report.mode, Mode::Infrared);
}

#[test]
fn a_mode_change_over_a_gap_shows_only_as_another_mode() {
    let mut camera = Camera::steady();
    camera.arrival += 5000;
    let report = camera.report(&Picture::flat(100).with_chroma(140));
    assert_eq!(report.activity, Activity::WarmingUp);
    assert_eq!(report.mode, Mode::Day);
}

#[test]
fn infrared_after_a_start_between_the_limits_is_a_mode_change() {
    let between = Picture::flat(100).with_chroma_distance(60_000);
    let mut camera = Camera::new();
    camera.see_times(&between, 25);
    assert_eq!(camera.report(&between).mode, Mode::Day);
    let seen = camera.see(&Picture::flat(100));
    assert_eq!(seen, Seen::Step(StepCause::ModeChange, 0));
}

#[test]
fn debug_of_an_analyser_shows_no_picture() {
    let mut camera = Camera::new();
    camera.see(&Picture::flat(77));
    let shown = format!("{:?}", camera.analyser);
    assert!(shown.contains("Background { is_filled: true, .. }"));
    assert!(!shown.contains("77.0") && shown.len() < 1000, "{shown}");
}

#[test]
fn reports_can_be_made_without_pictures() {
    let (cells, track) = (block(5, 5, 2, 2), TrackId::for_test(4));
    let blobs = [Blob::for_test(cells, track)];
    let joined = [JoinedTracks {
        from: TrackId::for_test(7),
        into: track,
    }];
    let frame = ValidFrame::for_test(cells, true, &blobs, &joined);
    assert_eq!((*frame.cells(), frame.is_settling()), (cells, true));
    assert_eq!(
        (*frame.blobs()[0].cells(), frame.blobs()[0].track()),
        (cells, track)
    );
    assert_eq!(frame.joined(), joined);
}

#[test]
fn a_kept_report_says_all_that_the_report_said() {
    let track = TrackId::for_test;
    let cells = block(3, 4, 2, 2);
    let blobs = [
        Blob::for_test(cells, track(7)),
        Blob::for_test(cells, track(8)),
    ];
    let joined = [JoinedTracks {
        from: track(8),
        into: track(7),
    }];
    let ended = [EndedTrack {
        id: track(5),
        first: 30,
        last: 41,
    }];
    let step = |cause| LightStep {
        cause,
        changed: cells,
    };
    for activity in [
        Activity::WarmingUp,
        Activity::LightStep(step(StepCause::Brightness)),
        Activity::LightStep(step(StepCause::ModeChange)),
        Activity::Valid(ValidFrame::for_test(cells, true, &blobs, &joined)),
        Activity::Valid(ValidFrame::for_test(CellSet::default(), false, &[], &[])),
    ] {
        for (mode, is_plain) in [(Mode::Day, true), (Mode::Infrared, false)] {
            let report = Report {
                frame: 44,
                mode,
                is_plain,
                spread: 25_500,
                is_step_while_settling: is_plain,
                is_repeat: !is_plain,
                ended: &ended,
                activity,
            };
            assert_eq!(KeptReport::from(report).report(), report);
        }
    }
}

#[test]
fn a_first_picture_between_the_limits_counts_as_day() {
    let between = Picture::flat(100).with_chroma_distance(60_000);
    let mut camera = Camera::new();
    assert_eq!(camera.report(&between).mode, Mode::Day);
}

#[test]
fn a_change_in_the_warm_up_gives_no_result_and_settles_for_15_frames() {
    let (night, day) = (Picture::flat(100), Picture::flat(100).with_chroma(140));
    // (frames before the change, frames without a result after it)
    for (before, after) in [(3, 21), (9, 15), (24, 15)] {
        let mut camera = Camera::new();
        assert_eq!(camera.see_times(&night, before), vec![Seen::Warm; before]);
        assert_eq!(camera.see(&day), Seen::Warm);
        assert_eq!(camera.see_times(&day, after), vec![Seen::Warm; after]);
        assert_eq!(camera.see(&day), calm(false), "change after {before}");
    }
}

#[test]
fn a_light_step_in_the_warm_up_replaces_the_background() {
    let (up, down) = (block(0, 0, 32, 7), block(0, 17, 32, 7));
    let (lit, _) = paint(&up, &down, &CellSet::default());
    let mut camera = Camera::new();
    camera.see_times(&Picture::flat(100), 24);
    assert_eq!(camera.see_times(&lit, 16), vec![Seen::Warm; 16]);
    assert_eq!(camera.see(&lit), calm(false));
}

#[test]
fn a_gap_or_restart_starts_a_new_warm_up() {
    let other = Picture::wall();
    let cases: [(&str, Change<()>, bool); 5] = [
        ("media gap", |c| c.media += 801, true),
        ("arrival gap", |c| c.arrival += 801, true),
        ("clock back", |c| c.arrival -= 201, true),
        ("restart", |c| c.analyser.restart(), true),
        (
            "one second",
            |c| {
                c.media += 800;
                c.arrival += 800;
            },
            false,
        ),
    ];
    for (name, happen, is_new) in cases {
        let mut camera = Camera::steady();
        happen(&mut camera);
        if is_new {
            // The old background is gone: the other picture is not a change.
            assert_eq!(camera.see_times(&other, 25), vec![Seen::Warm; 25], "{name}");
            assert_eq!(camera.see(&other), calm(false), "{name}");
        } else {
            assert_eq!(camera.see(&Picture::flat(100)), calm(false), "{name}");
        }
    }
}

#[test]
fn nothing_of_the_old_background_is_left_after_a_gap() {
    let mut camera = Camera::new();
    camera.see_times(&Picture::flat(0), 2);
    camera.arrival += 5000;
    let with_block = |level| {
        let mut picture = Picture::flat(0);
        picture.fill_cells(&block(5, 5, 3, 3), level);
        picture
    };
    camera.see_times(&with_block(240), 25);
    // 10 levels are no change. A rest of the old background would add
    // 240 * 0.8^25 = 0.9 and make it one.
    assert_eq!(camera.see(&with_block(250)), calm(false));
}

#[test]
fn a_covered_lens_is_reported_with_any_activity() {
    let mut camera = Camera::steady();
    assert!(!camera.report(&Picture::wall()).is_plain);
    assert!(camera.report(&Picture::flat(100)).is_plain);
    assert!(camera.report(&Picture::flat(100).with_chroma(140)).is_plain);
    assert!(Camera::new().report(&Picture::flat(100)).is_plain);
}

#[test]
fn light_steps_gaps_and_restarts_end_all_tracks() {
    let cases: [(&str, Change<Picture>); 3] = [
        ("step", |_| Picture::flat(100).with_chroma(140)),
        ("gap", |camera| {
            camera.arrival += 5000;
            Picture::flat(100)
        }),
        ("restart", |camera| {
            camera.analyser.restart();
            Picture::flat(100)
        }),
    ];
    for (name, next) in cases {
        let mut camera = Camera::steady();
        let mut picture = Picture::flat(100);
        picture.fill_cells(&block(5, 5, 2, 4), 200);
        picture.fill_cells(&block(15, 5, 2, 4), 200);
        assert_eq!(camera.report(&picture).ended, [], "{name}");
        let last = next(&mut camera);
        let report = camera.report(&last);
        assert_eq!(report.frame, 26);
        let ended: Vec<_> = report.ended.iter().map(|t| (t.first, t.last)).collect();
        assert_eq!(ended, [(25, 25), (25, 25)], "{name}");
        assert_eq!(camera.report(&last).ended, [], "{name}: only once");
    }
}

static STILL: LazyLock<Picture> = LazyLock::new(Picture::wall);

/// A picture made of a wall or nothing but noise, some rectangles and any
/// colour.
fn any_picture() -> impl Strategy<Value = Picture> {
    let part = (
        0_usize..320,
        0_usize..240,
        1_usize..320,
        1_usize..240,
        any::<u8>(),
    );
    let parts = proptest::collection::vec(part, 0..4);
    (any::<bool>(), any::<u32>(), parts, 126_u8..131).prop_map(|(wild, seed, parts, chroma)| {
        let mut picture = STILL.clone();
        if wild {
            let mut dice = Dice::new(seed);
            for y in (0..240).step_by(5) {
                for x in (0..320).step_by(5) {
                    picture.fill(x, y, 5, 5, u8::try_from(dice.roll(256)).unwrap());
                }
            }
        }
        for (x, y, width, height, level) in parts {
            picture.fill(x, y, width, height, level);
        }
        picture.with_chroma(chroma)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    #[test]
    fn any_pictures_and_times_give_consistent_reports(
        frames in proptest::collection::vec(
            (any_picture(), prop_oneof![9 => 0_u64..1001, 1 => any::<u64>()]),
            1..10,
        )
    ) {
        let mut one = Camera::steady();
        let mut two = one.clone();
        for (number, (picture, step)) in (25_u64..).zip(&frames) {
            for camera in [&mut one, &mut two] {
                camera.arrival = camera.arrival.saturating_add(*step).min(u64::MAX - 200);
            }
            let again = format!("{:?}", two.report(picture));
            let report = one.report(picture);
            prop_assert_eq!(format!("{:?}", report), again);
            prop_assert_eq!(report.frame, number);
            for track in report.ended {
                prop_assert!(track.first <= track.last && track.last < number);
            }
            match report.activity {
                Activity::WarmingUp => {}
                Activity::LightStep(step) => prop_assert!(
                    step.cause == StepCause::ModeChange || step.changed.len() > 384
                ),
                Activity::Valid(frame) => {
                    let cells = frame.cells();
                    prop_assert!(cells.len() <= 384);
                    prop_assert!(cells.iter().all(|cell| cell.column() < 32 && cell.row() < 24));
                    let blobs: Vec<CellSet> = frame.blobs().iter().map(|b| *b.cells()).collect();
                    let expected = if frame.is_wide_change() { CellSet::default() } else { *cells };
                    prop_assert_eq!(union(&blobs), expected);
                }
            }
        }
    }
}

/// The reference of `detector_tests` compares the bytes of all its scenes as well.
#[test]
fn a_repeat_is_the_same_picture_as_the_frame_before() {
    let mut camera = Camera::new();
    let wall = Picture::wall();
    assert!(!camera.report(&Picture::flat(0)).is_repeat, "the first one");
    assert!(camera.report(&Picture::flat(0)).is_repeat);
    assert!(!camera.report(&wall).is_repeat);
    assert!(camera.report(&wall).is_repeat);
    // The last pixel, by one level, and back.
    let mut other = wall.clone();
    let level = 1 + other.frame().luma()[FRAME_WIDTH * FRAME_HEIGHT - 1];
    other.fill(FRAME_WIDTH - 1, FRAME_HEIGHT - 1, 1, 1, level);
    for picture in [&other, &wall] {
        assert!(!camera.report(picture).is_repeat);
        assert!(camera.report(picture).is_repeat);
    }
    // Colour does not count, and a gap does not hide that the stream is stuck.
    assert!(camera.report(&wall.clone().with_chroma(140)).is_repeat);
    camera.arrival += 60_000;
    let report = camera.report(&wall);
    assert!(report.is_repeat && report.activity == Activity::WarmingUp);
}
