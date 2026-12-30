use serde_json::{Value, json};
use wardenlens_core::motion::{
    Activity, Blob, CellSet, LightStep, Mode, MotionMask, Report, StepCause, TrackId, ValidFrame,
};

use super::super::measure::Measures;
use super::super::reader::{Cause, Hole};
use super::super::report;

/// 2026-01-31T00:00:00Z.
const MIDNIGHT: i64 = 1_769_817_600_000;
const HOUR: i64 = 3_600_000;

/// Frames of 200 ms through the mask and the measurement.
struct Stage {
    mask: MotionMask,
    measures: Measures,
    frame: u64,
    at: i64,
    mode: Mode,
}

/// 2 by 2 cells of cloth.
fn cloth() -> CellSet {
    place(10, 10)
}

pub(super) fn place(column: u8, row: u8) -> CellSet {
    use wardenlens_core::motion::Cell;
    let cells = [(0, 0), (1, 0), (0, 1), (1, 1)];
    let cell = |(x, y): (u8, u8)| Cell::new(column + x, row + y).unwrap();
    cells.into_iter().map(cell).collect()
}

impl Stage {
    fn new(at: i64) -> Self {
        Self {
            mask: MotionMask::new(),
            measures: Measures::default(),
            frame: 0,
            at,
            mode: Mode::Infrared,
        }
    }

    fn push(&mut self, activity: Activity<'_>, is_damaged: bool) {
        let report = Report {
            frame: self.frame,
            mode: self.mode,
            is_plain: false,
            spread: 0,
            is_step_while_settling: false,
            is_repeat: false,
            ended: &[],
            activity,
        };
        let end = self.mask.observe(&report);
        self.measures
            .observe((&report, self.at), is_damaged, &self.mask, end);
        self.frame += 1;
        self.at += 200;
    }

    /// `count` frames in which one track is at `cells`, or nothing moves.
    fn frames(&mut self, count: u64, cells: Option<CellSet>) {
        for _ in 0..count {
            let blob = cells.map(|cells| Blob::for_test(cells, TrackId::for_test(1)));
            let cells = cells.unwrap_or(nothing());
            let blobs = blob.as_slice();
            let frame = ValidFrame::for_test(cells, false, blobs, &[]);
            self.push(Activity::Valid(frame), false);
        }
    }

    /// Slots of 5 minutes in which the cloth moves for 2 s of every 20 s.
    fn windy(&mut self, slots: u64) {
        for _ in 0..slots * 15 {
            self.frames(10, Some(cloth()));
            self.frames(90, None);
        }
    }

    fn calm(&mut self, slots: u64) {
        self.frames(slots * 1500, None);
    }

    fn json(self) -> Value {
        self.measures.json()
    }
}

#[test]
fn slots_and_hours_are_counted_by_what_the_mask_says() {
    let mut stage = Stage::new(MIDNIGHT);
    stage.windy(3);
    stage.calm(9);
    stage.mode = Mode::Day;
    // Three slots with motion make an hour one with motion; two do not. A slot that starts with another mode than the
    // one before it ended with teaches nothing.
    stage.windy(3);
    stage.calm(9);
    // The last slot is not over.
    stage.frames(1499, None);
    let report = stage.json();
    let slots = &report["slots_of_5_min"];
    let row = |seen: u32, trained: u32, share: f64| json!({"seen": seen, "trained": trained, "trained_share": share});
    assert_eq!(slots["infrared"], row(12, 3, 0.25));
    assert_eq!(slots["day"], row(12, 2, 0.167));
    assert_eq!(slots["all"], row(24, 5, 0.208));
    assert_eq!(
        slots["untrained_by_cause"],
        json!({"too_little_motion": 18, "picture_mode": 1})
    );
    assert_eq!(slots["places_kept_from_training_by_cause"], json!({}));
    assert_eq!(report["hours"], json!({"seen": 2, "with_motion": 1}));
    assert_eq!(report["first_frame"], "2026-01-31T00:00:00Z");
    assert_eq!(report["last_frame"], "2026-01-31T02:04:59Z");
}

#[test]
fn what_kept_a_slot_from_training_is_counted() {
    let mut stage = Stage::new(MIDNIGHT);
    // Something as large as 5 by 5 cells, again and again.
    let large: CellSet = [0, 2, 3]
        .into_iter()
        .flat_map(|x| [0, 2, 3].map(|y| place(5 + x, 5 + y)))
        .flat_map(|cells| cells.iter().collect::<Vec<_>>())
        .collect();
    assert_eq!(large.len(), 25);
    for _ in 0..15 {
        stage.frames(10, Some(large));
        stage.frames(90, None);
    }
    // The camera changes to day within a slot.
    stage.frames(700, None);
    stage.mode = Mode::Day;
    stage.frames(800, None);
    // One damaged frame, in the first of two slots.
    stage.push(Activity::WarmingUp, true);
    stage.calm(2);
    let slots = &stage.json()["slots_of_5_min"];
    let causes = json!({
        "size": 1,
        "picture_mode": 1,
        "too_little_motion_and_warm_up": 1,
        "too_little_motion": 1,
    });
    assert_eq!(slots["untrained_by_cause"], causes);
    let kept = json!({"size": 1});
    assert_eq!(slots["places_kept_from_training_by_cause"], kept);
}

/// A warm-up takes movement from the slot in which it is, whatever started it, and from no other one.
#[test]
fn a_slot_with_a_warm_up_is_told_apart() {
    for is_damaged in [false, true] {
        let mut stage = Stage::new(MIDNIGHT);
        stage.calm(1);
        stage.frames(700, None);
        stage.push(Activity::WarmingUp, is_damaged);
        stage.frames(800, None);
        stage.calm(1);
        // It trains all the same, and says nothing about the next one.
        stage.push(Activity::WarmingUp, is_damaged);
        stage.windy(1);
        stage.calm(1);
        let slots = &stage.json()["slots_of_5_min"];
        let causes = json!({"too_little_motion": 3, "too_little_motion_and_warm_up": 1});
        assert_eq!(slots["untrained_by_cause"], causes, "{is_damaged}");
    }
}

/// The end of every track and the 15 frames that do not train take movement as a warm-up does. A slot with both had the longer
/// of the two.
#[test]
fn a_slot_with_a_light_step_is_told_apart() {
    let step = Activity::LightStep(LightStep {
        cause: StepCause::Brightness,
        changed: nothing(),
    });
    let mut stage = Stage::new(MIDNIGHT);
    stage.frames(700, None);
    stage.push(step, false);
    stage.frames(800, None);
    stage.calm(1);
    stage.push(step, false);
    stage.push(Activity::WarmingUp, false);
    stage.calm(1);
    // It trains all the same, and says nothing about the next one.
    stage.push(step, false);
    stage.windy(1);
    stage.calm(1);
    let slots = &stage.json()["slots_of_5_min"];
    let causes = json!({
        "too_little_motion": 2,
        "too_little_motion_and_light_step": 1,
        "too_little_motion_and_warm_up": 1,
    });
    assert_eq!(slots["untrained_by_cause"], causes);
}

/// The limits of ADR 0017 section 3 can be checked: how near each mode came to them, and how many pictures were plain.
#[test]
fn pictures_are_told_by_mode() {
    let mut stage = Stage::new(MIDNIGHT);
    let blank = super::event::report(0, &[]);
    for (mode, is_plain, colour) in [
        (Mode::Day, false, 512),
        (Mode::Day, true, 187),
        (Mode::Day, false, 930),
        (Mode::Day, false, 600),
        (Mode::Infrared, true, 0),
    ] {
        let report = Report {
            mode,
            is_plain,
            ..blank
        };
        stage.measures.picture(&report, colour);
    }
    let expected = json!({
        "day": {"frames": 4, "plain": 1, "colour_from": 1.87, "colour_to": 9.3},
        "infrared": {"frames": 1, "plain": 1, "colour_from": 0.0, "colour_to": 0.0},
    });
    assert_eq!(stage.json()["pictures"], expected);
    let nothing = json!({"frames": 0, "plain": 0, "colour_from": null, "colour_to": null});
    let stage = Stage::new(MIDNIGHT).json();
    assert_eq!(stage["pictures"]["day"], nothing);
}

/// A place is learned with 6 hours of motion over at least 17 hours. Each day says how large the mask was at its end.
#[test]
fn the_mask_is_told_by_day() {
    let mut stage = Stage::new(MIDNIGHT + 18 * HOUR);
    // 5 hours with motion on the first day, the 6th at 04:00, 10 hours after the first. The 7th is 25 hours
    // after it, in the 4th block of 8 hours.
    for hour in 0..32 {
        let windy = u64::from(matches!(hour, 0..5 | 10 | 25)) * 3;
        stage.windy(windy);
        stage.calm(12 - windy);
    }
    // The same cloth, now that it is learned.
    stage.windy(1);
    let days = stage.json()["days"].clone();
    let numbers = |key: &str| [0, 1, 2].map(|n| days[n][key].clone());
    let dates = ["2026-01-31", "2026-02-01", "2026-02-02"];
    assert_eq!(numbers("date"), dates.map(Value::from));
    assert_eq!(
        numbers("analysed_hours"),
        [6.0, 24.0, 2.08].map(Value::from)
    );
    assert_eq!(numbers("slots"), [72, 288, 25].map(Value::from));
    assert_eq!(numbers("slots_trained"), [15, 6, 1].map(Value::from));
    let size = |learned: u32, area: u32| {
        json!({
            "day": {"learned": 0, "with_border": 0, "of": 768},
            "infrared": {"learned": learned, "with_border": area, "of": 768},
        })
    };
    // 2 by 2 cells, and 4 by 4 with their border.
    let sizes = [size(0, 0), size(4, 16), size(4, 16)];
    assert_eq!(numbers("mask_cells_at_the_end"), sizes);
    // Each time the cloth moved is an imagined event: 15 in a slot, before it is learned and after.
    let events = [225, 90, 15].map(Value::from);
    let [first, second, third] = numbers("imagined_events");
    let found = [
        &first["moved_outside"],
        &second["moved_outside"],
        &third["usual_motion"],
    ];
    assert_eq!(found.map(Clone::clone), events);
}

/// A day in which no slot ended has the mask of the day before.
#[test]
fn a_new_day_begins_with_the_mask_of_the_last_one() {
    let mut stage = Stage::new(MIDNIGHT - 300_000);
    stage.calm(1);
    stage.frames(1, None);
    let days = stage.json()["days"].clone();
    assert_eq!(days[1]["slots"], 0);
    assert_eq!(days[1]["mask_cells_at_the_end"]["day"]["learned"], 0);
}

#[test]
fn frames_are_counted_by_what_they_are() {
    let mut stage = Stage::new(MIDNIGHT);
    stage.push(Activity::WarmingUp, false);
    stage.push(Activity::WarmingUp, true);
    let changed = cloth();
    stage.push(
        Activity::LightStep(LightStep {
            cause: StepCause::Brightness,
            changed,
        }),
        false,
    );
    stage.push(
        Activity::Valid(ValidFrame::for_test(nothing(), true, &[], &[])),
        false,
    );
    let all: CellSet = (0..15)
        .flat_map(|x| (0..12).map(move |y| (2 * x, 2 * y)))
        .flat_map(|(x, y)| place(x, y).iter().collect::<Vec<_>>())
        .collect();
    stage.push(
        Activity::Valid(ValidFrame::for_test(all, false, &[], &[])),
        false,
    );
    stage.frames(2, None);
    let report = stage.json();
    let frames = json!({
        "warming_up": 1, "damaged": 1, "light_step": 1, "settling": 1, "wide_change": 1, "compared": 2,
    });
    assert_eq!(report["frames"], frames);
}

/// Movement is one as long as its pauses are no longer than the 5 s for which the engine holds an event open.
#[test]
fn movement_ends_with_a_pause_of_more_than_5_s() {
    // The frames in between, so that the movements are 5.0 s and 5.2 s apart.
    for (pause, lengths, longest) in [
        (24, json!({"under_1_min": 1}), 20),
        (25, json!({"under_10_s": 2}), 7),
    ] {
        let mut stage = Stage::new(MIDNIGHT);
        // 7.6 s each.
        stage.frames(39, Some(cloth()));
        stage.frames(pause, None);
        stage.frames(39, Some(cloth()));
        let movement = &stage.json()["movement_without_a_pause"];
        assert_eq!(movement["lengths"], lengths, "{pause}");
        assert_eq!(movement["longest_s"], longest, "{pause}");
        assert_eq!(movement["longest_bridged_s"], longest, "{pause}");
        assert_eq!(movement["as_long_as_max_open"], 0);
    }
}

/// Frames that say nothing neither end a movement nor prove one: what was seen is told, and that it was cut.
#[test]
fn frames_that_say_nothing_cut_a_movement() {
    // Movement of 40 s, this many frames that say nothing, `calm` frames before and after them, and movement again.
    for (unknown, calm, cut, bridged) in [
        (1, 0, 2, 80),
        (49, 0, 2, 89),
        // Over 10 s nobody can say anything.
        (50, 0, 2, 39),
        (25, 10, 2, 88),
        // The recording ends in the second movement, so that one is cut at least.
        // The calm frames alone are a pause of over 5 s.
        (25, 13, 2, 39),
        (25, 24, 2, 39),
        (25, 25, 1, 39),
        (0, 0, 1, 79),
    ] {
        let mut stage = Stage::new(MIDNIGHT);
        for part in 0..2 {
            stage.frames(200, Some(cloth()));
            if part == 0 {
                stage.frames(calm, None);
                (0..unknown).for_each(|_| stage.push(Activity::WarmingUp, false));
                stage.frames(calm, None);
            }
        }
        let movement = stage.json()["movement_without_a_pause"].clone();
        let is_one = unknown == 0;
        let told = |name: &str| movement[name].as_i64().unwrap();
        assert_eq!(
            told("longest_s"),
            if is_one { 79 } else { 39 },
            "{unknown} {calm}"
        );
        assert_eq!(told("cut_by_unknown_frames"), cut, "{unknown} {calm}");
        assert_eq!(told("longest_bridged_s"), bridged, "{unknown} {calm}");
    }
}

/// A movement could go on after the last frame, unless it has been calm for longer than the hold time.
#[test]
fn a_movement_at_the_last_frame_is_cut() {
    for (calm, cut) in [(0, 1), (24, 1), (25, 0), (100, 0)] {
        let mut stage = Stage::new(MIDNIGHT);
        stage.frames(50, Some(cloth()));
        stage.frames(calm, None);
        let movement = &stage.json()["movement_without_a_pause"];
        assert_eq!(movement["cut_by_unknown_frames"], cut, "{calm}");
        assert_eq!(movement["longest_s"], 9, "{calm}");
    }
}

/// Nobody knows either what moved in a time without video, or for how long.
#[test]
fn lost_video_cuts_a_movement() {
    let mut stage = Stage::new(MIDNIGHT);
    stage.frames(200, Some(cloth()));
    stage.at += 60_000;
    (0..25).for_each(|_| stage.push(Activity::WarmingUp, false));
    stage.frames(200, Some(cloth()));
    let movement = &stage.json()["movement_without_a_pause"];
    assert_eq!(movement["longest_s"], 39);
    assert_eq!(movement["cut_by_unknown_frames"], 2);
    assert_eq!(movement["longest_bridged_s"], 39);
}

/// 26 frames of each kind, 5.2 s, between two movements of 10 s.
#[test]
fn each_kind_of_frame_says_what_it_can_about_movement() {
    let changed = cloth();
    let calm =
        |is_settling| Activity::Valid(ValidFrame::for_test(nothing(), is_settling, &[], &[]));
    let light = Activity::LightStep(LightStep {
        cause: StepCause::Brightness,
        changed,
    });
    let all: CellSet = (0..15)
        .flat_map(|x| (0..12).map(move |y| (2 * x, 2 * y)))
        .flat_map(|(x, y)| place(x, y).iter().collect::<Vec<_>>())
        .collect();
    let wide = Activity::Valid(ValidFrame::for_test(all, false, &[], &[]));
    // The longest one that was seen, how many were cut, and the longest one with what nobody saw.
    for (name, activity, is_damaged, expected) in [
        ("calm", calm(false), false, [9, 1, 9]),
        ("damaged", calm(false), true, [9, 2, 25]),
        ("warming up", Activity::WarmingUp, false, [9, 2, 25]),
        ("light step", light, false, [9, 2, 25]),
        ("settling", calm(true), false, [9, 2, 25]),
        ("wide change", wide, false, [25, 1, 25]),
    ] {
        let mut stage = Stage::new(MIDNIGHT);
        stage.frames(50, Some(cloth()));
        (0..26).for_each(|_| stage.push(activity, is_damaged));
        stage.frames(50, Some(cloth()));
        let movement = &stage.json()["movement_without_a_pause"];
        let told = ["longest_s", "cut_by_unknown_frames", "longest_bridged_s"];
        let told = told.map(|key| movement[key].as_i64().unwrap());
        assert_eq!(told, expected, "{name}");
    }
}

#[test]
fn movement_is_sorted_by_its_length() {
    for (frames, name, reached) in [
        (50, "under_10_s", 0),
        (51, "under_1_min", 0),
        (300, "under_1_min", 0),
        (301, "under_5_min", 0),
        (1501, "under_1_h", 0),
        // 600 s: the engine closes such an event itself.
        (3000, "under_1_h", 0),
        (3001, "under_1_h", 1),
        (18_001, "1_h_or_more", 1),
    ] {
        let mut stage = Stage::new(MIDNIGHT);
        stage.frames(frames, Some(cloth()));
        let movement = &stage.json()["movement_without_a_pause"];
        assert_eq!(movement["lengths"], json!({name: 1}), "{frames}");
        assert_eq!(movement["as_long_as_max_open"], reached, "{frames}");
    }
}

/// Events of 10 s are imagined while something moves, and the judge says what it would find in each.
#[test]
fn imagined_events_show_what_the_judge_would_find() {
    let mut stage = Stage::new(MIDNIGHT);
    stage.calm(1);
    // Cloth in a place that is not learned, for 2 s.
    stage.frames(10, Some(cloth()));
    stage.frames(100, None);
    // Somebody walks 20 cells.
    for step in 0..20 {
        stage.frames(2, Some(place(5 + step, 15)));
    }
    stage.frames(100, None);
    // An event that is not over is not counted.
    stage.frames(5, Some(cloth()));
    let found = stage.json()["days"][0]["imagined_events"].clone();
    assert_eq!(found, json!({"moved_outside": 2}));
}

/// The judge looks at an event until 400 ms after its close. What it finds then is what counts.
#[test]
fn an_imagined_event_waits_for_the_last_look() {
    let mut stage = Stage::new(MIDNIGHT);
    stage.calm(1);
    // One frame is too little to say that something moved outside the mask. The close is at frame 50; three frames say it.
    stage.frames(1, Some(cloth()));
    stage.frames(49, None);
    stage.frames(3, Some(cloth()));
    stage.frames(20, None);
    let found = stage.json()["days"][0]["imagined_events"].clone();
    assert_eq!(found, json!({"moved_outside": 1}));
}

#[test]
fn lost_video_is_told_by_cause() {
    let hole = |from, to, why| Hole { from, to, why };
    let holes = [
        hole(0, 1500, Cause::Gap),
        hole(5000, 8600, Cause::Gap),
        hole(9, 9, Cause::MissingFile),
    ];
    let expected = json!({
        "count": {"gap": 2, "missing_file": 1},
        "seconds": {"gap": 5, "missing_file": 0},
    });
    assert_eq!(report::holes(&holes), expected);
}

#[test]
fn the_text_has_every_value_of_the_document() {
    let document = json!({
        "complete": true,
        "cameras": [
            {"camera": "a", "counts": {}, "learning": {"first_frame": null, "slots": {"all": {"seen": 2}}}},
            {"camera": "b", "counts": {"x": 1, "y": 0.5}},
        ],
    });
    let mut lines: Vec<_> = report::text(&document).lines().map(str::to_owned).collect();
    let mut expected = vec![
        "complete: true",
        "cameras:",
        "  camera: a",
        "  counts: none",
        "  learning:",
        "    first frame: -",
        "    slots:",
        "      all: seen 2",
        "cameras:",
        "  camera: b",
        "  counts: x 1, y 0.5",
    ];
    // The order of the fields is that of the JSON library.
    lines.sort_unstable();
    expected.sort_unstable();
    assert_eq!(lines, expected);
}

pub(super) fn nothing() -> CellSet {
    std::iter::empty().collect()
}
