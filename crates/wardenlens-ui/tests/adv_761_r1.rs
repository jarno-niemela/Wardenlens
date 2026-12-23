//! Adversarial tests for task #761 (the Archive page plays recordings), round 1. Host only, public API.

use wardenlens_ui::api::types::StorageTier;
use wardenlens_ui::archive::TierSpan;
use wardenlens_ui::archive_open::{
    Gesture, Press, TOUCH_SLOP_PX, arrival_day, choose_camera, gesture, opened_from_archive,
    play_label, play_time,
};
use wardenlens_ui::routes::{fullscreen_camera, playback_path, playback_time};
use wardenlens_ui::timeline::Span;

/// 2026-01-15T00:00:00Z.
const DAY_FROM: i64 = 1_768_435_200_000;
const DAY_TO: i64 = DAY_FROM + 86_400_000;

fn tier(start: i64, end: i64, tier: StorageTier) -> TierSpan {
    TierSpan {
        span: Span {
            start_ms: start,
            end_ms: end,
        },
        tier,
    }
}

// ---- click or drag ----

/// A mouse that moves 200 px away from where it went down is a drag, whatever time the page reads under it. At the edge of
/// the day the page's time is clamped (`Axis::px_to_ms`), so the time does not move while the pointer does (pointer capture
/// keeps the events coming outside the drawing).
#[test]
fn a_mouse_dragged_200px_past_the_edge_of_the_day_is_not_a_click() {
    let down = Press::new(0.0, 0.0);
    let moved = down.moved(-200.0, 0.0, true);
    assert_eq!(gesture(moved, "mouse", false), Gesture::Drag);
    let down = Press::new(900.0, 0.0);
    let moved = down.moved(1100.0, 0.0, true);
    assert_eq!(gesture(moved, "mouse", false), Gesture::Drag);
}

/// Every pointer type the platform reports: a pen and a touch are judged by pixels, a mouse by the time.
#[test]
fn pointer_types_table() {
    let down = Press::new(100.0, 0.0);
    let small = down.moved(100.0 + TOUCH_SLOP_PX - 0.5, 0.0, true);
    let big = down.moved(100.0 + TOUCH_SLOP_PX, 0.0, true);
    for kind in ["touch", "pen", ""] {
        assert_eq!(gesture(small, kind, false), Gesture::Click, "{kind}");
        assert_eq!(gesture(big, kind, false), Gesture::Drag, "{kind}");
        assert_eq!(gesture(down, kind, true), Gesture::Cancelled, "{kind}");
    }
    assert_eq!(gesture(small, "mouse", false), Gesture::Drag);
    assert_eq!(gesture(down, "mouse", false), Gesture::Click);
}

/// A mouse press that cannot read a time on a move (`None`) is a drag; one that never moved is a click.
#[test]
fn a_mouse_with_an_unreadable_time_on_a_move_is_a_drag() {
    let down = Press::new(10.0, 0.0);
    assert_eq!(
        gesture(down.moved(10.0, 0.0, false), "mouse", false),
        Gesture::Drag
    );
}

/// A NaN coordinate never makes a click, for any pointer type (the page's `clientX` is an integer, so an infinity cannot
/// reach `Press`).
#[test]
fn non_finite_coordinates_never_click() {
    for x in [f64::NAN] {
        for kind in ["mouse", "touch", "pen"] {
            let p = Press::new(x, 0.0);
            assert_ne!(gesture(p, kind, false), Gesture::Click, "{x} {kind} down");
            let p = Press::new(10.0, 0.0).moved(x, 0.0, true);
            assert_ne!(gesture(p, kind, false), Gesture::Click, "{x} {kind} moved");
        }
    }
}

/// The widest distance is monotone: any sequence of moves that once passes the threshold stays a drag.
#[test]
fn once_a_drag_always_a_drag_over_many_moves() {
    for kind in ["mouse", "touch"] {
        let mut p = Press::new(300.0, 0.0);
        p = p.moved(330.0, 0.0, true);
        for i in 0..1000 {
            let x = 300.0 + f64::from(i % 3) * 0.1;
            p = p.moved(x, 0.0, true);
        }
        assert_eq!(gesture(p, kind, false), Gesture::Drag, "{kind}");
    }
}

// ---- where it plays ----

/// Boundaries of the day: an empty day (no slack) still plays a click exactly on a stretch and never a gap. (A reversed day
/// is not reachable: `day_bounds` never returns one.)
#[test]
fn degenerate_days_still_play_on_a_stretch_and_never_a_gap() {
    let spans = [tier(DAY_FROM + 1_000, DAY_FROM + 61_000, StorageTier::Hot)];
    for (from, to) in [
        (DAY_FROM, DAY_FROM),
        (DAY_FROM, DAY_FROM + 999),
        (i64::MIN, i64::MAX),
    ] {
        assert_eq!(
            play_time(&spans, from, to, DAY_FROM + 30_000),
            Some(DAY_FROM + 30_000),
            "{from}..{to}"
        );
    }
    assert_eq!(
        play_time(&spans, DAY_FROM, DAY_FROM, DAY_FROM + 3_600_000),
        None
    );
}

/// A click never plays outside the stretch it is on: the result is always inside some stretch (or at its start).
#[test]
fn a_click_always_plays_inside_a_stretch() {
    let spans = [
        tier(
            DAY_FROM + 3_600_000,
            DAY_FROM + 3_660_000,
            StorageTier::Archive,
        ),
        tier(DAY_FROM + 3_600_500, DAY_FROM + 3_601_000, StorageTier::Hot),
        tier(DAY_FROM + 7_200_000, DAY_FROM + 7_200_400, StorageTier::Hot),
    ];
    let mut ms = DAY_FROM;
    while ms < DAY_TO {
        if let Some(t) = play_time(&spans, DAY_FROM, DAY_TO, ms) {
            assert!(
                spans
                    .iter()
                    .any(|s| s.span.start_ms <= t && t < s.span.end_ms),
                "a click at {ms} plays {t}, on no stretch"
            );
        }
        ms += 7_919;
    }
}

/// A list link at the earliest or latest time the route reads: a stretch starting before the readable range has no link
/// (it must not produce an address that plays something else).
#[test]
fn the_player_address_reads_back_or_is_none() {
    for ms in [i64::MIN, -1, 0, 1, DAY_FROM, i64::MAX] {
        if let Some(path) = playback_path("cam-1", ms) {
            let (p, q) = path.split_once('?').unwrap();
            assert_eq!(fullscreen_camera(p), Some("cam-1"));
            assert_eq!(playback_time(q), Some(ms));
        }
    }
    for bad in ["", "a b", "a?b", "a#b", "a/b", "..", "é", "a%20b", "a&t=1"] {
        assert_eq!(playback_path(bad, DAY_FROM), None, "{bad:?}");
    }
}

/// The label keeps a camera name with markup or RTL characters as plain text.
#[test]
fn the_label_is_plain_text() {
    assert_eq!(
        play_label("<b>\u{202e}Door", "03:00:00"),
        "Play <b>\u{202e}Door from 03:00:00"
    );
}

// ---- coming back ----

#[test]
fn the_memory_matches_only_the_same_address() {
    let r = wardenlens_ui::archive_open::Return {
        address: "/archive/cam-1".to_owned(),
        camera: "cam-1".to_owned(),
        day: wardenlens_ui::day::CivilDate::new(2026, 1, 14).unwrap(),
        scroll_y: 150,
        opened: "/live/cam-1?t=1768435200000".to_owned(),
    };
    assert!(opened_from_archive(Some(&r), "/live/cam-1?t=1768435200000"));
    for other in [
        "/live/cam-1",
        "/live/cam-1?t=1768435200001",
        "/live/cam-2?t=1768435200000",
        "/live/cam-1?t=1768435200000&x=1",
        "/live/cam-1?t=1768435200000#x",
        "",
    ] {
        assert!(!opened_from_archive(Some(&r), other), "{other}");
    }
    assert!(!opened_from_archive(None, "/live/cam-1?t=1768435200000"));
}

#[test]
fn camera_choice_edge_cases() {
    assert_eq!(choose_camera(None, None, &[]), None);
    assert_eq!(choose_camera(Some("x"), Some("y"), &[]), None);
    assert_eq!(choose_camera(Some(""), None, &["a"]), Some("a".to_owned()));
    assert_eq!(
        choose_camera(None, Some("b"), &["a", "b", "b"]),
        Some("b".to_owned())
    );
}

#[test]
fn arrival_day_never_is_after_today() {
    let d = |y, m, dd| wardenlens_ui::day::CivilDate::new(y, m, dd);
    let today = d(2026, 1, 15);
    assert_eq!(arrival_day(d(2026, 1, 16), today), today);
    assert_eq!(arrival_day(d(2026, 1, 15), today), today);
    assert_eq!(arrival_day(d(2025, 12, 31), today), d(2025, 12, 31));
    assert_eq!(arrival_day(None, None), None);
}

/// A one-pixel and a two-pixel mouse twitch is a click on every page width (a pixel is 262 s on a 330 px phone, 96 s at 900 px,
/// 36 s at 2400 px), three pixels a drag, and a drag far off the day or off the timeline's rows is a drag (ruling on #761 r2).
#[test]
fn a_mouse_twitch_of_one_or_two_pixels_is_a_click_and_three_a_drag_on_every_width() {
    for width in [330.0_f64, 900.0, 2400.0] {
        let per_px = 86_400_000.0 / width;
        assert!(per_px > 1_000.0, "{width}: a pixel is more than a second");
        for (px, want) in [
            (1.0, Gesture::Click),
            (2.0, Gesture::Click),
            (3.0, Gesture::Drag),
        ] {
            let right = Press::new(10.0, 5.0).moved(10.0 + px, 5.0, true);
            let up = Press::new(10.0, 5.0).moved(10.0, 5.0 - px, true);
            assert_eq!(gesture(right, "mouse", false), want, "{width} {px} right");
            assert_eq!(gesture(up, "mouse", false), want, "{width} {px} up");
        }
    }
    let off_day = Press::new(0.0, 5.0).moved(-200.0, 5.0, true);
    assert_eq!(gesture(off_day, "mouse", false), Gesture::Drag);
    let off_rows = Press::new(100.0, 5.0).moved(100.0, 305.0, true);
    assert_eq!(gesture(off_rows, "mouse", false), Gesture::Drag);
}
