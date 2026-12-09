//! Native tests of the motion rules (task #326), all at a fixed `now` (TEST-5).

use super::*;
use crate::api::types::{ModelDto, StreamsDto};

const NOW: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;
const WINDOW: i64 = 10 * MIN;

fn ev(id: u64, camera: &str, started: i64, ended: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: camera.to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: started,
        ended_at: ended,
        end_reason: ended.map(|_| "stopped".to_owned()),
        truncated: false,
    }
}

fn store(events: &[EventDto]) -> MotionStore {
    let mut s = MotionStore::new();
    for e in events {
        assert!(s.apply(e));
    }
    s
}

fn cam(id: &str) -> CameraDto {
    CameraDto {
        id: id.to_owned(),
        display_name: id.to_owned(),
        model: ModelDto {
            vendor: "acme".to_owned(),
            model: "m1".to_owned(),
        },
        host: "192.0.2.10".to_owned(),
        streams: StreamsDto {
            main: "rtsp://192.0.2.10/main".to_owned(),
            sub: None,
        },
        allow_basic_auth: false,
        connection: None,
    }
}

fn cams(ids: &[&str]) -> Vec<CameraDto> {
    ids.iter().map(|i| cam(i)).collect()
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn the_state_of_a_camera_at_each_point_of_its_life() {
    // (events, camera, expected): no events, open, just closed, one ms inside the window, exactly the window, past it.
    let table = [
        (vec![], "a", Motion::Idle),
        (vec![ev(1, "a", NOW - 5 * MIN, None)], "a", Motion::Active),
        (vec![ev(1, "a", NOW - 5 * MIN, None)], "b", Motion::Idle),
        (
            vec![ev(1, "a", NOW - 5 * MIN, Some(NOW))],
            "a",
            Motion::Recent,
        ),
        (
            vec![ev(1, "a", NOW - 20 * MIN, Some(NOW - WINDOW + 1))],
            "a",
            Motion::Recent,
        ),
        (
            vec![ev(1, "a", NOW - 20 * MIN, Some(NOW - WINDOW))],
            "a",
            Motion::Idle,
        ),
        (
            vec![ev(1, "a", NOW - 20 * MIN, Some(NOW - WINDOW - 1))],
            "a",
            Motion::Idle,
        ),
        // An end ahead of now (clock skew) is recent.
        (
            vec![ev(1, "a", NOW - MIN, Some(NOW + 5_000))],
            "a",
            Motion::Recent,
        ),
        // An open event beats a recent one, however old the open one is.
        (
            vec![
                ev(1, "a", NOW - 3 * MIN, Some(NOW - MIN)),
                ev(2, "a", NOW - 90 * MIN, None),
            ],
            "a",
            Motion::Active,
        ),
        // The latest end counts, not the latest start.
        (
            vec![
                ev(1, "a", NOW - 50 * MIN, Some(NOW - 2 * MIN)),
                ev(2, "a", NOW - 40 * MIN, Some(NOW - 30 * MIN)),
            ],
            "a",
            Motion::Recent,
        ),
    ];
    for (events, camera, want) in table {
        assert_eq!(
            store(&events).state(camera, NOW, WINDOW),
            want,
            "{events:?} {camera}"
        );
    }
}

#[test]
fn the_window_decides_and_a_zero_window_has_no_recent_motion() {
    let s = store(&[ev(1, "a", NOW - 30 * MIN, Some(NOW - 15 * MIN))]);
    assert_eq!(s.state("a", NOW, 15 * MIN), Motion::Idle);
    assert_eq!(s.state("a", NOW, 15 * MIN + 1), Motion::Recent);
    assert_eq!(s.state("a", NOW, 0), Motion::Idle);
    assert_eq!(s.state("a", NOW, i64::MIN), Motion::Idle);
    // Extremes never overflow.
    assert!(!is_recent(i64::MIN, i64::MAX, i64::MAX));
    assert!(is_recent(i64::MAX, i64::MIN, 1));
}

#[test]
fn an_events_end_is_final_in_every_order_of_arrival() {
    let open = ev(1, "a", NOW - 5 * MIN, None);
    let closed = ev(1, "a", NOW - 5 * MIN, Some(NOW - MIN));
    for order in [[&open, &closed], [&closed, &open]] {
        let mut s = MotionStore::new();
        for e in order {
            s.apply(e);
        }
        assert_eq!(s.state("a", NOW, WINDOW), Motion::Recent, "{order:?}");
        assert_eq!(s.event_count("a"), 1);
    }
    // A second close does not move the end.
    let mut s = store(&[closed]);
    s.apply(&ev(1, "a", NOW - 5 * MIN, Some(NOW - 9 * MIN)));
    assert_eq!(
        s.recent_event("a", NOW, WINDOW).map(|e| e.ended_at),
        Some(NOW - MIN)
    );
}

#[test]
fn the_lists_are_newest_first_with_ties_by_camera_id() {
    let events = [
        // Active: b opened 2 min ago, c 1 min ago, a and d at the same instant.
        ev(1, "b", NOW - 2 * MIN, None),
        ev(2, "c", NOW - MIN, None),
        ev(3, "d", NOW - 3 * MIN, None),
        ev(4, "a", NOW - 3 * MIN, None),
        // Recent: e ended 5 min ago, f 1 min ago, g and h at the same instant, i past the window.
        ev(5, "e", NOW - 8 * MIN, Some(NOW - 5 * MIN)),
        ev(6, "f", NOW - 8 * MIN, Some(NOW - MIN)),
        ev(7, "h", NOW - 8 * MIN, Some(NOW - 3 * MIN)),
        ev(8, "g", NOW - 8 * MIN, Some(NOW - 3 * MIN)),
        ev(9, "i", NOW - 40 * MIN, Some(NOW - 30 * MIN)),
    ];
    let lists = store(&events).lists(NOW, WINDOW);
    assert_eq!(lists.active, ids(&["c", "b", "a", "d"]));
    assert_eq!(lists.recent, ids(&["f", "g", "h", "e"]));
    // The arrival order changes nothing.
    let mut reversed = events.to_vec();
    reversed.reverse();
    assert_eq!(store(&reversed).lists(NOW, WINDOW), lists);
}

#[test]
fn an_active_camera_is_not_in_the_recent_list() {
    let s = store(&[
        ev(1, "a", NOW - 9 * MIN, Some(NOW - 8 * MIN)),
        ev(2, "a", NOW - MIN, None),
    ]);
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(lists.active, ids(&["a"]));
    assert_eq!(lists.recent, Vec::<String>::new());
}

#[test]
fn the_tile_order_is_active_recent_pinned_registry() {
    let registry = cams(&["a", "b", "c", "d", "e", "f"]);
    let s = store(&[
        ev(1, "e", NOW - MIN, None),
        ev(2, "d", NOW - 5 * MIN, Some(NOW - 4 * MIN)),
        ev(3, "c", NOW - 5 * MIN, Some(NOW - 2 * MIN)),
    ]);
    // Active e, recent c then d, pinned f, the rest in registry order.
    assert_eq!(
        motion_order(&registry, &s, NOW, WINDOW, &ids(&["f"])),
        [4, 2, 3, 5, 0, 1]
    );
    // With no events it is the registry order, and no camera is lost.
    assert_eq!(
        motion_order(&registry, &MotionStore::new(), NOW, WINDOW, &[]),
        [0, 1, 2, 3, 4, 5]
    );
    // The window boundary moves a camera from the recent group to the rest: exactly one window later c is idle, d too.
    // c ended 2 min ago and d 4 min ago: at `NOW + WINDOW - 4 min` d is idle, c is recent for 2 more minutes.
    assert_eq!(
        motion_order(&registry, &s, NOW + WINDOW - 4 * MIN, WINDOW, &[]),
        [4, 2, 0, 1, 3, 5]
    );
    assert_eq!(
        motion_order(&registry, &s, NOW + WINDOW - 2 * MIN, WINDOW, &[]),
        [4, 0, 1, 2, 3, 5]
    );
    // Events of a camera the registry does not have are ignored.
    let ghost = store(&[ev(9, "ghost", NOW, None)]);
    assert_eq!(
        motion_order(&registry, &ghost, NOW, WINDOW, &[]),
        [0, 1, 2, 3, 4, 5]
    );
}

#[test]
fn a_window_in_minutes_and_a_speed_are_clamped_and_zero_is_the_default() {
    for (minutes, ms) in [
        (0, 10 * MIN),
        (1, MIN),
        (10, 10 * MIN),
        (120, 120 * MIN),
        (121, 120 * MIN),
        (u32::MAX, 120 * MIN),
    ] {
        assert_eq!(window_ms(minutes), ms, "{minutes}");
    }
    for (speed, want) in [(0, 2), (1, 1), (2, 2), (8, 8), (9, 8), (u32::MAX, 8)] {
        assert_eq!(recap_speed(speed), want, "{speed}");
    }
}

#[test]
fn at_most_32_events_per_camera_and_the_oldest_closed_one_goes_first() {
    let mut s = MotionStore::new();
    // 40 closed events, started at 1..=40 minutes ago... the newest 32 stay.
    for n in 0..40_u64 {
        let started = NOW - 100 * MIN + i64::try_from(n).unwrap() * MIN;
        s.apply(&ev(n + 1, "a", started, Some(started + 1_000)));
    }
    assert_eq!(s.event_count("a"), MAX_EVENTS_PER_CAMERA);
    assert_eq!(s.markers("a", i64::MIN, i64::MAX, NOW).len(), 32);
    // The oldest were dropped: the first marker is event 9's start.
    assert_eq!(
        s.markers("a", i64::MIN, i64::MAX, NOW)[0].start,
        NOW - 100 * MIN + 8 * MIN
    );
    // An open event is kept over any closed one, even an old one.
    let mut s = MotionStore::new();
    s.apply(&ev(1000, "a", NOW - 500 * MIN, None));
    for n in 0..40_u64 {
        s.apply(&ev(n + 1, "a", NOW - MIN, Some(NOW)));
    }
    assert_eq!(s.event_count("a"), MAX_EVENTS_PER_CAMERA);
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Active);
    // With every event open the oldest start goes.
    let mut s = MotionStore::new();
    for n in 0..33_u64 {
        s.apply(&ev(
            n + 1,
            "a",
            NOW - 1000 + i64::try_from(n).unwrap(),
            None,
        ));
    }
    assert_eq!(s.event_count("a"), 32);
    assert_eq!(s.markers("a", i64::MIN, i64::MAX, NOW)[0].start, NOW - 999);
}

#[test]
fn an_old_event_does_not_displace_newer_ones_at_the_cap() {
    let mut s = MotionStore::new();
    for n in 0..32_u64 {
        s.apply(&ev(n + 10, "a", NOW - MIN, Some(NOW)));
    }
    s.apply(&ev(1, "a", NOW - 900 * MIN, Some(NOW - 899 * MIN)));
    assert_eq!(s.event_count("a"), 32);
    assert_eq!(s.markers("a", NOW - 1000 * MIN, NOW - 800 * MIN, NOW), []);
}

#[test]
fn at_most_512_cameras_and_a_bad_camera_id_is_not_held() {
    let mut s = MotionStore::new();
    for n in 0..MAX_CAMERAS {
        assert!(s.apply(&ev(1, &format!("cam-{n}"), NOW, None)));
    }
    assert_eq!(s.camera_count(), MAX_CAMERAS);
    // A new camera is refused; an event of a held camera is still taken.
    assert!(!s.apply(&ev(2, "one-more", NOW, None)));
    assert!(s.apply(&ev(3, "cam-0", NOW, None)));
    assert_eq!(s.camera_count(), MAX_CAMERAS);
    assert_eq!(s.state("one-more", NOW, WINDOW), Motion::Idle);
    // The id bounds: empty and over 128 bytes are refused, exactly 128 is held.
    let mut s = MotionStore::new();
    assert!(!s.apply(&ev(1, "", NOW, None)));
    assert!(!s.apply(&ev(1, &"x".repeat(MAX_CAMERA_ID_BYTES + 1), NOW, None)));
    assert!(s.apply(&ev(1, &"x".repeat(MAX_CAMERA_ID_BYTES), NOW, None)));
    assert_eq!(s.camera_count(), 1);
}

#[test]
fn a_snapshot_drops_open_events_it_does_not_list_and_asks_for_a_listing() {
    let mut s = store(&[
        ev(1, "a", NOW - 5 * MIN, None),
        ev(2, "b", NOW - 5 * MIN, None),
        ev(3, "c", NOW - 5 * MIN, Some(NOW - 4 * MIN)),
    ]);
    // The snapshot lists only a's event and a new one of d: b's is gone, c's closed event stays.
    let dropped = s.apply_snapshot(&[ev(1, "a", NOW - 5 * MIN, None), ev(4, "d", NOW, None)]);
    assert!(dropped);
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Active);
    assert_eq!(s.state("b", NOW, WINDOW), Motion::Idle);
    assert_eq!(s.state("c", NOW, WINDOW), Motion::Recent);
    assert_eq!(s.state("d", NOW, WINDOW), Motion::Active);
    assert_eq!(s.camera_count(), 3, "b has no event left and is not held");
    // The same snapshot again drops nothing.
    assert!(!s.apply_snapshot(&[ev(1, "a", NOW - 5 * MIN, None), ev(4, "d", NOW, None)]));
    // An empty snapshot closes nothing it does not know and drops every open event.
    assert!(s.apply_snapshot(&[]));
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Idle);
    assert_eq!(s.state("c", NOW, WINDOW), Motion::Recent);
}

/// TEST-9: every kind of step the socket's session can hand over, from every starting state.
#[test]
fn every_step_kind_is_applied_as_the_rules_say() {
    let open = ev(1, "a", NOW - MIN, None);
    let closed = ev(1, "a", NOW - MIN, Some(NOW));
    let starts: [(&str, MotionStore); 3] = [
        ("empty", MotionStore::new()),
        ("open", store(std::slice::from_ref(&open))),
        ("closed", store(std::slice::from_ref(&closed))),
    ];
    for (name, start) in starts {
        // Nothing changes nothing and asks for nothing.
        let mut s = start.clone();
        assert!(!s.apply_step(&Step::Nothing), "{name}");
        assert_eq!(s, start, "{name}");
        // An event message applies and asks for nothing.
        let mut s = start.clone();
        assert!(!s.apply_step(&Step::Event(open.clone())), "{name}");
        let want = if name == "closed" {
            Motion::Recent
        } else {
            Motion::Active
        };
        assert_eq!(s.state("a", NOW, WINDOW), want, "{name} opened");
        let mut s = start.clone();
        assert!(!s.apply_step(&Step::Event(closed.clone())), "{name}");
        assert_eq!(s.state("a", NOW, WINDOW), Motion::Recent, "{name} closed");
        // A snapshot: with the event open, with it missing, each with and without the session's flag.
        for requery in [false, true] {
            let mut s = start.clone();
            let ask = s.apply_step(&Step::Snapshot {
                open: vec![open.clone()],
                requery,
            });
            let want = if name == "closed" {
                Motion::Recent
            } else {
                Motion::Active
            };
            assert_eq!(s.state("a", NOW, WINDOW), want, "{name} snapshot with it");
            assert_eq!(ask, requery, "{name} snapshot with it, requery {requery}");
            let mut s = start.clone();
            let ask = s.apply_step(&Step::Snapshot {
                open: Vec::new(),
                requery,
            });
            let dropped = name == "open";
            assert_eq!(ask, requery || dropped, "{name} empty snapshot {requery}");
            let want = if name == "closed" {
                Motion::Recent
            } else {
                Motion::Idle
            };
            assert_eq!(s.state("a", NOW, WINDOW), want, "{name} empty snapshot");
        }
    }
}

#[test]
fn the_fullscreen_view_starts_at_the_latest_event_only_while_motion_is_recent() {
    let s = store(&[
        ev(1, "a", NOW - 30 * MIN, Some(NOW - 29 * MIN)),
        ev(2, "a", NOW - 8 * MIN, Some(NOW - 7 * MIN)),
        ev(3, "b", NOW - 8 * MIN, None),
        ev(4, "c", NOW - 40 * MIN, Some(NOW - 30 * MIN)),
        // Active with a recent closed event as well: live, whatever the closed one says.
        ev(5, "d", NOW - 8 * MIN, Some(NOW - 7 * MIN)),
        ev(6, "d", NOW - MIN, None),
    ]);
    assert_eq!(s.fullscreen_start("d", NOW, WINDOW), None, "active: live");
    assert_eq!(s.fullscreen_start("a", NOW, WINDOW), Some(NOW - 8 * MIN));
    assert_eq!(s.fullscreen_start("b", NOW, WINDOW), None, "active: live");
    assert_eq!(s.fullscreen_start("c", NOW, WINDOW), None, "idle: live");
    assert_eq!(s.fullscreen_start("none", NOW, WINDOW), None);
    // Exactly on the boundary it is live again.
    assert_eq!(
        s.fullscreen_start("a", NOW - 7 * MIN + WINDOW, WINDOW),
        None
    );
    assert_eq!(
        s.fullscreen_start("a", NOW - 7 * MIN + WINDOW - 1, WINDOW),
        Some(NOW - 8 * MIN)
    );
}

#[test]
fn the_markers_are_the_events_that_overlap_the_range() {
    let s = store(&[
        ev(1, "a", NOW - 100 * MIN, Some(NOW - 90 * MIN)),
        ev(2, "a", NOW - 61 * MIN, Some(NOW - 59 * MIN)),
        ev(3, "a", NOW - 30 * MIN, Some(NOW - 29 * MIN)),
        ev(4, "a", NOW - 2 * MIN, None),
        ev(5, "b", NOW - 30 * MIN, Some(NOW - 29 * MIN)),
    ]);
    let from = NOW - 60 * MIN;
    assert_eq!(
        s.markers("a", from, NOW, NOW),
        [
            Marker {
                id: 2,
                start: NOW - 61 * MIN,
                end: NOW - 59 * MIN
            },
            Marker {
                id: 3,
                start: NOW - 30 * MIN,
                end: NOW - 29 * MIN
            },
            Marker {
                id: 4,
                start: NOW - 2 * MIN,
                end: NOW
            },
        ]
    );
    // The edges are inclusive: an event that ended exactly at `from`, one that started exactly at `to`.
    let edge = store(&[
        ev(1, "a", from - MIN, Some(from)),
        ev(2, "a", NOW, Some(NOW + MIN)),
        ev(3, "a", from - 2 * MIN, Some(from - 1)),
    ]);
    assert_eq!(edge.markers("a", from, NOW, NOW).len(), 2);
    assert_eq!(s.markers("ghost", from, NOW, NOW), Vec::<Marker>::new());
}

#[test]
fn only_the_first_four_recent_cameras_hold_a_recap() {
    let names = ["a", "b", "c", "d", "e", "f"];
    let events: Vec<EventDto> = names
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let n = i64::try_from(n).unwrap();
            ev(
                u64::try_from(n).unwrap() + 1,
                c,
                NOW - 9 * MIN,
                Some(NOW - 8 * MIN + n * 1_000),
            )
        })
        .collect();
    let s = store(&events);
    let lists = s.lists(NOW, WINDOW);
    // Latest end first: f, e, d, c, b, a.
    assert_eq!(lists.recent, ids(&["f", "e", "d", "c", "b", "a"]));
    let keys: Vec<Option<u64>> = names
        .iter()
        .map(|c| s.recap_key(c, &lists, NOW, WINDOW))
        .collect();
    // The first four of the recent list: f, e, d, c (ids 6, 5, 4, 3); b and a hold none.
    assert_eq!(keys, [None, None, Some(3), Some(4), Some(5), Some(6)]);
    // An active camera has no recap key, and neither has an idle one.
    let s = store(&[
        ev(1, "a", NOW - MIN, None),
        ev(2, "b", NOW - 40 * MIN, Some(NOW - 30 * MIN)),
    ]);
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(s.recap_key("a", &lists, NOW, WINDOW), None);
    assert_eq!(s.recap_key("b", &lists, NOW, WINDOW), None);
}

#[test]
fn the_recap_key_follows_the_latest_closed_event() {
    let mut s = store(&[ev(1, "a", NOW - 9 * MIN, Some(NOW - 8 * MIN))]);
    let key = |s: &MotionStore| s.recap_key("a", &s.lists(NOW, WINDOW), NOW, WINDOW);
    assert_eq!(key(&s), Some(1));
    s.apply(&ev(2, "a", NOW - 5 * MIN, Some(NOW - 4 * MIN)));
    assert_eq!(key(&s), Some(2));
    // An older event closing late does not take the key back.
    s.apply(&ev(3, "a", NOW - 9 * MIN, Some(NOW - 6 * MIN)));
    assert_eq!(key(&s), Some(2));
}

#[test]
fn the_listing_asks_for_the_longest_window_in_one_bounded_page() {
    let pairs = list_pairs(1_768_478_400_000).unwrap();
    assert_eq!(
        pairs,
        [
            ("from", "2026-01-15T10:00:00.000Z".to_owned()),
            ("limit", "100".to_owned())
        ]
    );
    // Only parameters of the events operation, each once, and no `kind` (which would need an upper bound).
    let names: Vec<&str> = pairs.iter().map(|(k, _)| *k).collect();
    assert_eq!(names, ["from", "limit"]);
    for (name, _) in &pairs {
        assert!(
            crate::api::ops::LIST_EVENTS
                .query
                .iter()
                .any(|q| q.name == *name)
        );
    }
    // The span is the longest window a preference allows.
    assert_eq!(LIST_SPAN_MS, window_ms(MINUTES_RANGE.1));
    // A date that cannot be written is no query.
    assert_eq!(list_pairs(i64::MIN), None);
}

#[test]
fn motion_attributes_are_distinct() {
    let mut a = [Motion::Active, Motion::Recent, Motion::Idle].map(Motion::attribute);
    a.sort_unstable();
    assert_eq!(a, ["active", "idle", "recent"]);
}

#[test]
fn a_refused_recap_is_asked_for_again_eight_times_thirty_seconds_apart() {
    assert_eq!(
        recap_retry_delay_ms(0),
        None,
        "no failure yet: nothing to wait for"
    );
    for failures in 1..=RECAP_RETRIES {
        assert_eq!(recap_retry_delay_ms(failures), Some(30_000), "{failures}");
    }
    assert_eq!(recap_retry_delay_ms(RECAP_RETRIES + 1), None);
    assert_eq!(recap_retry_delay_ms(u32::MAX), None);
    // The schedule covers the arrival bound of the server's recap (240 s).
    assert!(u64::from(RECAP_RETRIES) * u64::from(RECAP_RETRY_MS) >= 240_000);
}

#[test]
fn only_a_held_recap_is_shown_and_every_status_has_its_own_attribute() {
    let all = [
        RecapStatus::None,
        RecapStatus::Loading,
        RecapStatus::Playing,
        RecapStatus::Paused,
        RecapStatus::Failed,
    ];
    let shown: Vec<bool> = all.iter().map(|s| s.shows_recap()).collect();
    assert_eq!(shown, [false, false, true, true, false]);
    let mut attrs = all.map(RecapStatus::attribute);
    attrs.sort_unstable();
    assert_eq!(attrs, ["failed", "loading", "none", "paused", "playing"]);
}

#[test]
fn a_listing_read_after_the_snapshot_cannot_open_an_event_the_socket_does_not_know() {
    let listed = [
        ev(1, "a", NOW - 5 * MIN, None),
        ev(2, "b", NOW - 5 * MIN, Some(NOW - MIN)),
    ];
    // Before the snapshot: the open event is taken (the snapshot will confirm or drop it).
    let mut s = MotionStore::new();
    s.apply_listing(&listed, false);
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Active);
    assert_eq!(s.state("b", NOW, WINDOW), Motion::Recent);
    // After it: only the closed event.
    let mut s = MotionStore::new();
    s.apply_listing(&listed, true);
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Idle);
    assert_eq!(s.state("b", NOW, WINDOW), Motion::Recent);
    // An event the socket opened stays open, and the listing's closed copy closes it.
    let mut s = store(&[ev(1, "a", NOW - 5 * MIN, None)]);
    s.apply_listing(&listed, true);
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Active);
    s.apply_listing(&[ev(1, "a", NOW - 5 * MIN, Some(NOW))], true);
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Recent);
}

fn ev_reason(id: u64, camera: &str, started: i64, ended: i64, reason: &str) -> EventDto {
    let mut e = ev(id, camera, started, Some(ended));
    e.end_reason = Some(reason.to_owned());
    e
}

/// Every end reason of ADR 0007 against ADR 0008 section 10's eligibility, and what the store makes of it.
#[test]
fn only_events_the_server_would_serve_get_a_recap_key() {
    for (reason, eligible) in [
        ("stopped", true),
        ("max_duration", true),
        ("source_lost", true),
        ("restart", false),
        ("abandoned", false),
        ("some_future_reason", false),
    ] {
        assert_eq!(recap_eligible(Some(reason)), eligible, "{reason}");
        let s = store(&[ev_reason(1, "a", NOW - 5 * MIN, NOW - 4 * MIN, reason)]);
        let lists = s.lists(NOW, WINDOW);
        assert_eq!(s.state("a", NOW, WINDOW), Motion::Recent, "{reason}");
        assert_eq!(
            s.recap_key("a", &lists, NOW, WINDOW),
            eligible.then_some(1),
            "{reason}"
        );
    }
    assert!(!recap_eligible(None));
}

#[test]
fn the_key_is_the_latest_eligible_event_not_a_later_ineligible_one() {
    let mut s = store(&[ev(1, "a", NOW - 9 * MIN, Some(NOW - 8 * MIN))]);
    s.apply(&ev_reason(2, "a", NOW - 5 * MIN, NOW - 2 * MIN, "restart"));
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(s.recap_key("a", &lists, NOW, WINDOW), Some(1));
    // The close that arrives later on an open event carries its reason too.
    let mut s = store(&[ev(1, "a", NOW - 9 * MIN, Some(NOW - 8 * MIN))]);
    s.apply(&ev(2, "a", NOW - 5 * MIN, None));
    s.apply(&ev_reason(
        2,
        "a",
        NOW - 5 * MIN,
        NOW - 2 * MIN,
        "abandoned",
    ));
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(s.recap_key("a", &lists, NOW, WINDOW), Some(1));
    s.apply(&ev(3, "a", NOW - 4 * MIN, Some(NOW - 3 * MIN)));
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(s.recap_key("a", &lists, NOW, WINDOW), Some(3));
}

/// The user's window can be longer than the server's recap window: past the server's, the tile is amber with no recap key.
#[test]
fn no_recap_is_asked_for_an_event_older_than_the_servers_recap_window() {
    let user_window = window_ms(120);
    for (ended_ago, key) in [
        (RECAP_SERVER_WINDOW_MS - 1, Some(1)),
        (RECAP_SERVER_WINDOW_MS, None),
        (RECAP_SERVER_WINDOW_MS + 1, None),
        (60 * MIN, None),
    ] {
        let s = store(&[ev(1, "a", NOW - ended_ago - MIN, Some(NOW - ended_ago))]);
        let lists = s.lists(NOW, user_window);
        assert_eq!(
            s.state("a", NOW, user_window),
            Motion::Recent,
            "{ended_ago}"
        );
        assert_eq!(
            s.recap_key("a", &lists, NOW, user_window),
            key,
            "{ended_ago}"
        );
    }
    // A shorter user window still wins.
    let s = store(&[ev(1, "a", NOW - 4 * MIN, Some(NOW - 3 * MIN))]);
    let lists = s.lists(NOW, 2 * MIN);
    assert_eq!(s.recap_key("a", &lists, NOW, 2 * MIN), None);
}

/// What a refused recap comes to, status by status, through the page's own answer and notice rules: only `425` (not indexed
/// yet) and a busy or failing server are asked again; a `404` is final (ADR 0008 section 10).
#[test]
fn a_refused_recap_is_asked_again_only_when_asking_again_can_help() {
    use crate::stream::plan::answer;
    use crate::timeline::{Notice, notice_for};
    for (status, code, retry) in [
        (404, Some("no_qualifying_event"), false),
        (404, None, false),
        (425, None, true),
        (425, Some("not_indexed"), true),
        (403, None, false),
        (400, Some("empty_range"), false),
        (422, Some("no_sync_start"), false),
        (413, Some("clip_too_large"), false),
        // A `429` or `503` that is still refused after the fetch's own `Retry-After` retries.
        (503, None, true),
        (429, None, true),
        (500, None, true),
    ] {
        let notice = notice_for(status, code, answer(status, code, None));
        assert_eq!(
            recap_is_asked_again(notice),
            retry,
            "{status} {code:?}: {notice:?}"
        );
    }
    // Every notice, not just those a status can reach.
    for (notice, retry) in [
        (Notice::None, false),
        (Notice::Loading, false),
        (Notice::NoRecording, false),
        (Notice::Busy, true),
        (Notice::NotIndexed, true),
        (Notice::TooLarge, false),
        (Notice::Unplayable, false),
        (Notice::Failed, true),
        (Notice::ArchiveUnavailable, false),
        (Notice::SpanTooLong, false),
    ] {
        assert_eq!(recap_is_asked_again(notice), retry, "{notice:?}");
    }
}

/// An open `motion` and `person` event with the same start: two markers, two keys.
#[test]
fn markers_carry_the_event_id_so_simultaneous_events_have_distinct_keys() {
    let mut person = ev(2, "a", NOW - 2 * MIN, None);
    person.kind = "person".to_owned();
    let s = store(&[ev(1, "a", NOW - 2 * MIN, None), person]);
    let marks = s.markers("a", NOW - 60 * MIN, NOW, NOW);
    let ids: Vec<u64> = marks.iter().map(|m| m.id).collect();
    assert_eq!(ids, [1, 2]);
}

/// The closed event that ended last is the one eviction keeps, however long it is.
#[test]
fn eviction_goes_by_the_end_of_a_closed_event() {
    let mut s = MotionStore::new();
    s.apply(&ev(1, "a", NOW - 60 * MIN, Some(NOW - MIN)));
    for n in 0..32_i64 {
        let start = NOW - 59 * MIN + n * 30_000;
        s.apply(&ev(
            u64::try_from(n).unwrap() + 2,
            "a",
            start,
            Some(start + 10_000),
        ));
    }
    assert_eq!(s.event_count("a"), MAX_EVENTS_PER_CAMERA);
    assert_eq!(s.recent_event("a", NOW, WINDOW).map(|e| e.id), Some(1));
    // The earliest end is the victim: event 2 went, event 3 stayed.
    let ids: Vec<u64> = s
        .markers("a", i64::MIN, i64::MAX, NOW)
        .iter()
        .map(|m| m.id)
        .collect();
    assert!(!ids.contains(&2) && ids.contains(&3));
}
