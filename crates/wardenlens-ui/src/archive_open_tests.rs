//! Tests of the pure part of opening a recording from the Archive page (task #761). Host only.

use super::*;
use crate::api::types::StorageTier;
use crate::routes::{playback_path, playback_time};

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

fn press_at(x: i32) -> Press {
    Press::new(f64::from(x), 50.0)
}

/// The pointer moved to column `x`, row 50 (where it went down), with a readable time.
fn move_to(p: Press, x: i32) -> Press {
    p.moved(f64::from(x), 50.0, true)
}

/// The pointer moved to row `y`, column `x`.
fn move_xy(p: Press, x: f64, y: f64) -> Press {
    p.moved(x, y, true)
}

#[test]
fn a_mouse_is_a_click_up_to_two_pixels_either_way_and_a_drag_from_three() {
    let down = press_at(100);
    assert_eq!(gesture(down, "mouse", false), Gesture::Click, "still");
    // Along the timeline, both directions: 1 and 2 px are a click, 3 px (and past) a drag.
    for (dx, want) in [
        (1, Gesture::Click),
        (-1, Gesture::Click),
        (2, Gesture::Click),
        (-2, Gesture::Click),
        (3, Gesture::Drag),
        (-3, Gesture::Drag),
        (4, Gesture::Drag),
    ] {
        assert_eq!(
            gesture(move_to(down, 100 + dx), "mouse", false),
            want,
            "dx {dx}"
        );
    }
    // Across the timeline: the same rule.
    for (dy, want) in [
        (1.0, Gesture::Click),
        (2.0, Gesture::Click),
        (-2.0, Gesture::Click),
        (3.0, Gesture::Drag),
        (-3.0, Gesture::Drag),
        (400.0, Gesture::Drag),
    ] {
        assert_eq!(
            gesture(move_xy(down, 100.0, 50.0 + dy), "mouse", false),
            want,
            "dy {dy}"
        );
    }
    // The widest of the two axes decides, not their sum or the last move: 2 px and 2 px is a click, 3 px on one a drag.
    assert_eq!(
        gesture(move_xy(down, 102.0, 52.0), "mouse", false),
        Gesture::Click
    );
    assert_eq!(
        gesture(move_xy(down, 102.0, 53.0), "mouse", false),
        Gesture::Drag
    );
}

#[test]
fn a_one_pixel_mouse_twitch_is_a_click_on_every_width() {
    // 1 px is 262 s on a 330 px phone, 96 s at 900 px and 36 s at 2400 px: the pixel rule does not depend on the width.
    for width in [330.0_f64, 900.0, 2400.0] {
        let per_px = 86_400.0 / width;
        assert!(per_px > 1.0, "a pixel is more than the selection's 1 s");
        let p = Press::new(10.0, 10.0).moved(11.0, 10.0, true);
        assert_eq!(gesture(p, "mouse", false), Gesture::Click, "{width}");
    }
}

#[test]
fn a_mouse_dragged_far_off_the_day_is_a_drag_whatever_time_is_read_under_it() {
    // At the edge of the day the time under the pointer is clamped (it does not change), the pixels are not.
    for (down, to) in [(0.0, -200.0), (900.0, 1100.0)] {
        let p = Press::new(down, 20.0).moved(to, 20.0, true);
        assert_eq!(gesture(p, "mouse", false), Gesture::Drag, "{down}->{to}");
    }
    // And far off the timeline's rows.
    let p = Press::new(500.0, 20.0).moved(500.0, 900.0, true);
    assert_eq!(gesture(p, "mouse", false), Gesture::Drag);
}

#[test]
fn a_mouse_drag_of_three_pixels_selects_and_never_plays() {
    // 3 px is 288 s of a 900 px day: a range an export takes. It must select, never play.
    let down = press_at(100);
    assert_eq!(gesture(move_to(down, 103), "mouse", false), Gesture::Drag);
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
        // -1, exact and +1 around the slop, both directions.
        for (x, want) in [
            (100.0 + TOUCH_SLOP_PX - 0.5, Gesture::Click),
            (100.0 - TOUCH_SLOP_PX + 0.5, Gesture::Click),
            (100.0 + TOUCH_SLOP_PX, Gesture::Drag),
            (100.0 - TOUCH_SLOP_PX, Gesture::Drag),
            (100.0 + TOUCH_SLOP_PX + 0.5, Gesture::Drag),
        ] {
            assert_eq!(
                gesture(move_xy(p, x, 50.0), pointer, false),
                want,
                "{pointer} {x}"
            );
        }
        // A finger's tap is judged along the timeline: a sideways drift is the browser's scroll (it cancels).
        assert_eq!(
            gesture(move_xy(p, 100.0, 80.0), pointer, false),
            Gesture::Click,
            "{pointer} vertical"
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
    let p = move_xy(move_xy(press_at(50), 50.0, 90.0), 50.0, 50.0);
    assert_eq!(gesture(p, "mouse", false), Gesture::Drag, "across and back");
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
            gesture(Press::new(f64::NAN, 5.0), pointer, false),
            Gesture::Drag,
            "{pointer} NaN press"
        );
        assert_eq!(
            gesture(press_at(1).moved(f64::NAN, 50.0, true), pointer, false),
            Gesture::Drag,
            "{pointer} NaN move"
        );
        assert_eq!(
            gesture(press_at(1).moved(f64::INFINITY, 50.0, true), pointer, false),
            Gesture::Drag,
            "{pointer} infinity"
        );
        // A later number does not make a NaN press steady again.
        let p = press_at(1)
            .moved(f64::NAN, 50.0, true)
            .moved(1.0, 50.0, true);
        assert_eq!(
            gesture(p, pointer, false),
            Gesture::Drag,
            "{pointer} NaN then still"
        );
    }
    // A NaN row is as bad for a mouse (a finger is judged along the timeline only).
    assert_eq!(
        gesture(Press::new(1.0, f64::NAN), "mouse", false),
        Gesture::Drag
    );
    assert_eq!(
        gesture(press_at(1).moved(1.0, f64::NAN, true), "mouse", false),
        Gesture::Drag
    );
    // The page cannot say what time the pointer is over (no axis): a mouse is not still, and a finger is judged by pixels.
    let lost = press_at(1).moved(1.0, 50.0, false);
    assert_eq!(gesture(lost, "mouse", false), Gesture::Drag);
    assert_eq!(gesture(lost, "touch", false), Gesture::Click);
    // Once blind, always blind.
    assert_eq!(
        gesture(lost.moved(1.0, 50.0, true), "mouse", false),
        Gesture::Drag
    );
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
    let path = playback_path("cam-sub", ms).unwrap();
    assert_eq!(path, format!("/live/cam-sub?t={ms}"));
    let (_, query) = path.split_once('?').unwrap();
    assert_eq!(playback_time(query), Some(ms));
    // The route refuses what it could not read back.
    assert_eq!(playback_path("a/b", ms), None);
    assert_eq!(playback_path("", ms), None);
    assert_eq!(playback_path("cam", 5), None);
    assert_eq!(playback_path("cam", i64::MAX), None);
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
        address: "/archive/cam-sub".to_owned(),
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

// ---- which camera an address shows --------------------------------------------------------------------------------

/// What was left at `address` with `camera` shown.
fn left_at(address: &str, camera: &str) -> Return {
    Return {
        address: address.to_owned(),
        camera: camera.to_owned(),
        ..memory("/live/cam-sub?t=1768478400000")
    }
}

#[test]
fn the_memory_of_this_very_address_wins_then_the_address_then_the_first_camera() {
    let ids = ["cam-a", "cam-b", "cam-c"];
    // (address, the memory's address and camera, the camera shown)
    let table = [
        // No memory: the address, else the first.
        ("/archive", None, "cam-a"),
        ("/archive/cam-b", None, "cam-b"),
        ("/archive/cam-c", None, "cam-c"),
        ("/archive/gone", None, "cam-a"),
        ("/archive/CAM-B", None, "cam-a"),
        ("/archive/cam-b/2026-01-15", None, "cam-a"),
        // Left at this address: it wins over the address and over the first.
        ("/archive", Some(("/archive", "cam-c")), "cam-c"),
        ("/archive/cam-b", Some(("/archive/cam-b", "cam-c")), "cam-c"),
        ("/archive/gone", Some(("/archive/gone", "cam-c")), "cam-c"),
        // Left at another address: as if there were none.
        ("/archive", Some(("/archive/cam-c", "cam-c")), "cam-a"),
        ("/archive/cam-b", Some(("/archive/cam-c", "cam-c")), "cam-b"),
        ("/archive/cam-b", Some(("/archive", "cam-c")), "cam-b"),
        ("/archive/gone", Some(("/archive", "cam-c")), "cam-a"),
        // Left at this address, but its camera is gone: the address, else the first.
        ("/archive/cam-b", Some(("/archive/cam-b", "gone")), "cam-b"),
        ("/archive", Some(("/archive", "gone")), "cam-a"),
    ];
    for (address, left, want) in table {
        let left = left.map(|(at, camera)| left_at(at, camera));
        assert_eq!(
            camera_at(address, left.as_ref(), &ids).as_deref(),
            Some(want),
            "{address} with {left:?}"
        );
        assert_eq!(camera_at(address, left.as_ref(), &[]), None, "{address}");
    }
}

#[test]
fn an_address_that_names_no_listed_camera_is_said_with_the_camera_shown_instead() {
    let ids = ["cam-a", "cam-b"];
    let said = |address: &str| camera_not_found(address, &ids, "Front door");
    for address in ["/archive", "/archive/cam-a", "/archive/cam-b"] {
        assert_eq!(said(address), None, "{address}");
    }
    let longest = "x".repeat(64);
    for id in ["gone", "CAM-A", "cam-a~", longest.as_str()] {
        assert_eq!(
            said(&format!("/archive/{id}")),
            Some(format!(
                "Camera not found: {id}. Showing Front door instead."
            ))
        );
    }
    // What is no camera id is not repeated: a second segment, an escape, an over-long one.
    let too_long = format!("/archive/{longest}x");
    for address in [
        "/archive/cam-a/2026-01-15",
        "/archive/cam%2Da",
        "/archive/<b>",
        too_long.as_str(),
    ] {
        assert_eq!(
            said(address).as_deref(),
            Some("Camera not found: the address does not name one. Showing Front door instead."),
            "{address}"
        );
    }
    // With no camera at all there is none to show instead: the page's own notice says that.
    assert_eq!(camera_not_found("/archive/gone", &[], ""), None);
}
