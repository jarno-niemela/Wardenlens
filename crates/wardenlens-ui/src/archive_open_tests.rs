//! Tests of the pure part of opening a recording from the Archive page (task #761). Host only.

use super::*;
use crate::api::types::StorageTier;
use crate::routes::playback_time;

/// 2026-01-15T00:00:00Z, the start of a day.
const DAY_FROM: i64 = 1_768_435_200_000;
const DAY_TO: i64 = DAY_FROM + 86_400_000;
/// One drawing unit of the day, milliseconds.
const UNIT: i64 = 86_400;

fn span(start: i64, end: i64, tier: StorageTier) -> TierSpan {
    TierSpan {
        span: Span {
            start_ms: start,
            end_ms: end,
        },
        tier,
    }
}

// ---- click or drag ------------------------------------------------------------------------------------------------

/// The time under the pointer at pixel `x` of a day drawn 900 px wide (96 s a pixel).
fn ms_at(x: i32) -> i64 {
    DAY_FROM.saturating_add(i64::from(x).saturating_mul(96_000))
}

fn press_at(x: i32) -> Press {
    Press::new(f64::from(x), ms_at(x))
}

fn move_to(p: Press, x: i32) -> Press {
    p.moved(f64::from(x), Some(ms_at(x)))
}

/// A move to a fractional pixel, for a finger (whose tap is judged by pixels; the time is not read).
fn slide(p: Press, x: f64) -> Press {
    p.moved(x, Some(DAY_FROM))
}

#[test]
fn a_mouse_is_a_click_inside_the_selections_own_threshold_and_a_drag_at_it() {
    let down = Press::new(100.0, DAY_FROM);
    let at = |ms_off: i64| down.moved(100.0, Some(DAY_FROM.saturating_add(ms_off)));
    assert_eq!(gesture(down, "mouse", false), Gesture::Click, "still");
    // -1, exact and +1 around `MIN_RANGE_MS`, both directions: the threshold itself is a drag, as it is a selection.
    assert_eq!(
        gesture(at(MIN_RANGE_MS - 1), "mouse", false),
        Gesture::Click
    );
    assert_eq!(
        gesture(at(-(MIN_RANGE_MS - 1)), "mouse", false),
        Gesture::Click
    );
    assert_eq!(gesture(at(MIN_RANGE_MS), "mouse", false), Gesture::Drag);
    assert_eq!(gesture(at(-MIN_RANGE_MS), "mouse", false), Gesture::Drag);
    assert_eq!(gesture(at(MIN_RANGE_MS + 1), "mouse", false), Gesture::Drag);
}

#[test]
fn a_mouse_drag_of_the_shortest_export_is_a_drag_not_a_click() {
    // 300 s is the longest range an export takes: three pixels of a 900 px day. It must select, never play.
    let down = press_at(100);
    assert_eq!(gesture(move_to(down, 103), "mouse", false), Gesture::Drag);
    assert_eq!(gesture(move_to(down, 101), "mouse", false), Gesture::Drag);
    assert!(ms_at(103).saturating_sub(ms_at(100)) <= crate::selection::MAX_RANGE_MS);
}

#[test]
fn a_finger_or_pen_is_a_tap_strictly_inside_its_slop() {
    for pointer in ["touch", "pen", ""] {
        let p = press_at(100);
        assert_eq!(
            gesture(p, pointer, false),
            Gesture::Click,
            "{pointer} still"
        );
        // -1, exact and +1 around the slop, both directions; the time moved is no part of a tap's judgement.
        assert_eq!(
            gesture(slide(p, 100.0 + TOUCH_SLOP_PX - 0.5), pointer, false),
            Gesture::Click,
            "{pointer} -"
        );
        assert_eq!(
            gesture(slide(p, 100.0 - TOUCH_SLOP_PX + 0.5), pointer, false),
            Gesture::Click,
            "{pointer} - left"
        );
        assert_eq!(
            gesture(slide(p, 100.0 + TOUCH_SLOP_PX), pointer, false),
            Gesture::Drag,
            "{pointer} exact"
        );
        assert_eq!(
            gesture(slide(p, 100.0 - TOUCH_SLOP_PX), pointer, false),
            Gesture::Drag,
            "{pointer} exact left"
        );
        assert_eq!(
            gesture(slide(p, 100.0 + TOUCH_SLOP_PX + 0.5), pointer, false),
            Gesture::Drag,
            "{pointer} +"
        );
    }
}

#[test]
fn a_finger_gets_a_tap_where_a_mouse_would_drag() {
    let p = move_to(press_at(0), 6);
    assert_eq!(gesture(p, "mouse", false), Gesture::Drag);
    assert_eq!(gesture(p, "touch", false), Gesture::Click);
}

#[test]
fn moving_away_and_back_is_still_a_drag() {
    let p = move_to(move_to(press_at(50), 90), 50);
    assert_eq!(gesture(p, "mouse", false), Gesture::Drag);
    assert_eq!(gesture(p, "touch", false), Gesture::Drag);
}

#[test]
fn a_cancelled_gesture_is_never_a_click_or_a_drag() {
    for pointer in ["mouse", "touch", "pen", ""] {
        let still = press_at(10);
        assert_eq!(
            gesture(still, pointer, true),
            Gesture::Cancelled,
            "{pointer} still"
        );
        assert_eq!(
            gesture(move_to(still, 500), pointer, true),
            Gesture::Cancelled,
            "{pointer} moved"
        );
    }
}

#[test]
fn a_position_that_cannot_be_read_never_opens_anything() {
    for pointer in ["mouse", "touch"] {
        assert_eq!(
            gesture(Press::new(f64::NAN, DAY_FROM), pointer, false),
            Gesture::Drag,
            "{pointer} NaN press"
        );
        assert_eq!(
            gesture(press_at(1).moved(f64::NAN, Some(ms_at(1))), pointer, false),
            Gesture::Drag,
            "{pointer} NaN move"
        );
        assert_eq!(
            gesture(
                press_at(1).moved(f64::INFINITY, Some(DAY_FROM)),
                pointer,
                false
            ),
            Gesture::Drag,
            "{pointer} infinity"
        );
        // A later number does not make a NaN press steady again.
        let p = press_at(1)
            .moved(f64::NAN, Some(ms_at(1)))
            .moved(1.0, Some(ms_at(1)));
        assert_eq!(
            gesture(p, pointer, false),
            Gesture::Drag,
            "{pointer} NaN then still"
        );
    }
    // The page cannot say what time the pointer is over (no axis): a mouse is not still, and a finger is judged by pixels.
    let lost = press_at(1).moved(1.0, None);
    assert_eq!(gesture(lost, "mouse", false), Gesture::Drag);
    assert_eq!(gesture(lost, "touch", false), Gesture::Click);
}

// ---- the time under the pointer -----------------------------------------------------------------------------------

#[test]
fn a_click_on_a_stretch_plays_from_the_time_under_the_pointer_in_either_tier() {
    let hot = span(
        DAY_FROM + 40_000_000,
        DAY_FROM + 40_600_000,
        StorageTier::Hot,
    );
    let archive = span(
        DAY_FROM + 10_000_000,
        DAY_FROM + 10_900_000,
        StorageTier::Archive,
    );
    let spans = [archive, hot];
    for s in spans {
        let inside = s.span.start_ms + 300_000;
        assert_eq!(
            play_time(&spans, DAY_FROM, DAY_TO, inside),
            Some(inside),
            "{:?}",
            s.tier
        );
        assert_eq!(
            play_time(&spans, DAY_FROM, DAY_TO, s.span.start_ms),
            Some(s.span.start_ms),
            "start {:?}",
            s.tier
        );
    }
}

#[test]
fn a_click_in_a_gap_plays_nothing_and_never_the_next_stretch() {
    let spans = [span(
        DAY_FROM + 10_000_000,
        DAY_FROM + 10_060_000,
        StorageTier::Hot,
    )];
    // Well before, well after, and a day's middle: no stretch, no player (the page keeps selecting).
    for ms in [
        DAY_FROM,
        DAY_FROM + 5_000_000,
        DAY_FROM + 50_000_000,
        DAY_TO - 1,
    ] {
        assert_eq!(play_time(&spans, DAY_FROM, DAY_TO, ms), None, "{ms}");
    }
    assert_eq!(play_time(&[], DAY_FROM, DAY_TO, DAY_FROM + 1), None);
}

#[test]
fn the_slack_is_three_drawing_units_of_the_day_and_not_of_an_hour() {
    // A one-minute stretch is far narrower than the two units it is drawn at: a click on the drawing is within three units.
    let s = span(
        DAY_FROM + 20_000_000,
        DAY_FROM + 20_060_000,
        StorageTier::Hot,
    );
    let spans = [s];
    let before = s.span.start_ms - 3 * UNIT;
    assert_eq!(
        play_time(&spans, DAY_FROM, DAY_TO, before),
        Some(s.span.start_ms),
        "3 units before: on it, from its start"
    );
    assert_eq!(
        play_time(&spans, DAY_FROM, DAY_TO, before - 1),
        None,
        "one ms past the slack"
    );
    let after = s.span.end_ms + 3 * UNIT;
    assert!(
        play_time(&spans, DAY_FROM, DAY_TO, after).is_some(),
        "3 units after"
    );
    assert_eq!(
        play_time(&spans, DAY_FROM, DAY_TO, after + 1),
        None,
        "one ms past the slack, after"
    );
    // The hour's slack is not what a day uses: 100 s before is a miss for the hour's slack and a hit for the day's.
    const { assert!(crate::timeline::CLICK_SLACK_MS < 100_000) };
    assert!(
        play_time(
            &spans,
            DAY_FROM,
            DAY_TO,
            s.span.start_ms.saturating_sub(100_000)
        )
        .is_some()
    );
}

#[test]
fn a_click_at_the_end_of_a_stretch_plays_from_a_time_that_holds_recording() {
    let s = span(
        DAY_FROM + 20_000_000,
        DAY_FROM + 20_600_000,
        StorageTier::Archive,
    );
    let at = play_time(&[s], DAY_FROM, DAY_TO, s.span.end_ms + UNIT).unwrap();
    assert!(at >= s.span.start_ms && at < s.span.end_ms, "{at}");
}

#[test]
fn of_two_stretches_in_reach_the_nearer_plays() {
    let a = span(
        DAY_FROM + 20_000_000,
        DAY_FROM + 20_060_000,
        StorageTier::Hot,
    );
    let b = span(
        DAY_FROM + 20_000_000 + 4 * UNIT + 60_000,
        DAY_FROM + 20_000_000 + 4 * UNIT + 120_000,
        StorageTier::Archive,
    );
    // Nearer to b's start than to a's end.
    let ms = b.span.start_ms - UNIT;
    assert_eq!(
        play_time(&[a, b], DAY_FROM, DAY_TO, ms),
        Some(b.span.start_ms)
    );
}

// ---- the address of the player ------------------------------------------------------------------------------------

#[test]
fn the_player_address_is_the_live_route_with_the_time_and_reads_back() {
    let ms = DAY_FROM + 1_234_000;
    let path = player_path("cam-sub", ms).unwrap();
    assert_eq!(path, format!("/live/cam-sub?t={ms}"));
    let (_, query) = path.split_once('?').unwrap();
    assert_eq!(playback_time(query), Some(ms));
    // The route refuses what it could not read back.
    assert_eq!(player_path("a/b", ms), None);
    assert_eq!(player_path("", ms), None);
    assert_eq!(player_path("cam", 5), None);
    assert_eq!(player_path("cam", i64::MAX), None);
}

#[test]
fn the_link_label_names_the_camera_and_the_start() {
    assert_eq!(
        play_label("Front door", "11:30:00"),
        "Play Front door from 11:30:00"
    );
}

// ---- coming back --------------------------------------------------------------------------------------------------

#[expect(
    clippy::unwrap_used,
    reason = "a helper outside the #[test] fns, which clippy.toml's in-test allowances do not reach; the dates are literals"
)]
fn date(y: i32, m: u8, d: u8) -> CivilDate {
    CivilDate::new(y, m, d).unwrap()
}

fn memory(opened: &str) -> Return {
    Return {
        camera: "cam-sub".to_owned(),
        day: date(2026, 1, 14),
        scroll_y: 320,
        opened: opened.to_owned(),
    }
}

#[test]
fn the_player_closes_with_a_step_back_only_at_the_address_the_archive_opened() {
    let m = memory("/live/cam-sub?t=1768478400000");
    assert!(opened_from_archive(
        Some(&m),
        "/live/cam-sub?t=1768478400000"
    ));
    // Another time, another camera, the live view, no memory: not this opening.
    assert!(!opened_from_archive(
        Some(&m),
        "/live/cam-sub?t=1768478400001"
    ));
    assert!(!opened_from_archive(
        Some(&m),
        "/live/cam-main?t=1768478400000"
    ));
    assert!(!opened_from_archive(Some(&m), "/live/cam-sub"));
    assert!(!opened_from_archive(None, "/live/cam-sub?t=1768478400000"));
}

#[test]
fn the_camera_is_the_chosen_one_then_the_remembered_one_then_the_first() {
    let ids = ["cam-a", "cam-b", "cam-c"];
    assert_eq!(
        choose_camera(Some("cam-c"), Some("cam-b"), &ids).as_deref(),
        Some("cam-c")
    );
    assert_eq!(
        choose_camera(None, Some("cam-b"), &ids).as_deref(),
        Some("cam-b")
    );
    // The chosen one is gone: the remembered one, then the first.
    assert_eq!(
        choose_camera(Some("gone"), Some("cam-b"), &ids).as_deref(),
        Some("cam-b")
    );
    assert_eq!(
        choose_camera(Some("gone"), Some("also-gone"), &ids).as_deref(),
        Some("cam-a")
    );
    assert_eq!(choose_camera(None, None, &ids).as_deref(), Some("cam-a"));
    assert_eq!(choose_camera(None, Some("cam-b"), &[]), None);
    assert_eq!(choose_camera(Some("cam-a"), None, &[]), None);
}

#[test]
fn the_day_is_the_remembered_one_unless_it_is_after_today() {
    let today = date(2026, 1, 15);
    assert_eq!(
        arrival_day(Some(date(2026, 1, 14)), Some(today)),
        Some(date(2026, 1, 14))
    );
    assert_eq!(arrival_day(Some(today), Some(today)), Some(today));
    assert_eq!(
        arrival_day(Some(date(2026, 1, 16)), Some(today)),
        Some(today)
    );
    assert_eq!(arrival_day(None, Some(today)), Some(today));
    assert_eq!(arrival_day(None, None), None);
    assert_eq!(arrival_day(Some(today), None), Some(today));
}
