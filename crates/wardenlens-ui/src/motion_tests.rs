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
        verdict: None,
        filter_reason: None,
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
        event_source: crate::api::types::EventSourceState::None,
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
        .map(|c| s.recap_key(c, &lists, &BTreeSet::new(), NOW, WINDOW))
        .collect();
    // The first four of the recent list: f, e, d, c (ids 6, 5, 4, 3); b and a hold none.
    assert_eq!(keys, [None, None, Some(3), Some(4), Some(5), Some(6)]);
    // An active camera has no recap key, and neither has an idle one.
    let s = store(&[
        ev(1, "a", NOW - MIN, None),
        ev(2, "b", NOW - 40 * MIN, Some(NOW - 30 * MIN)),
    ]);
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(
        s.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
        None
    );
    assert_eq!(
        s.recap_key("b", &lists, &BTreeSet::new(), NOW, WINDOW),
        None
    );
}

#[test]
fn the_recap_key_follows_the_latest_closed_event() {
    let mut s = store(&[ev(1, "a", NOW - 9 * MIN, Some(NOW - 8 * MIN))]);
    let key =
        |s: &MotionStore| s.recap_key("a", &s.lists(NOW, WINDOW), &BTreeSet::new(), NOW, WINDOW);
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
            s.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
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
    assert_eq!(
        s.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
        Some(1)
    );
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
    assert_eq!(
        s.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
        Some(1)
    );
    s.apply(&ev(3, "a", NOW - 4 * MIN, Some(NOW - 3 * MIN)));
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(
        s.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
        Some(3)
    );
}

/// The user's window can be longer than the server's recap window: past the server's, the tile is amber with no recap key.
#[test]
fn no_recap_is_asked_for_an_event_older_than_the_servers_recap_window() {
    let user_window = window_ms(120);
    for (ended_ago, key) in [
        (RECAP_WINDOW_FALLBACK_MS - 1, Some(1)),
        (RECAP_WINDOW_FALLBACK_MS, None),
        (RECAP_WINDOW_FALLBACK_MS + 1, None),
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
            s.recap_key("a", &lists, &BTreeSet::new(), NOW, user_window),
            key,
            "{ended_ago}"
        );
    }
    // A shorter user window still wins.
    let s = store(&[ev(1, "a", NOW - 4 * MIN, Some(NOW - 3 * MIN))]);
    let lists = s.lists(NOW, 2 * MIN);
    assert_eq!(
        s.recap_key("a", &lists, &BTreeSet::new(), NOW, 2 * MIN),
        None
    );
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

// ---- #617: recap slots, the listing's pages and the retry ledger -------------------------------------------------------

fn closed_ev(id: u64, camera: &str, ended: i64, reason: &str) -> EventDto {
    ev_reason(id, camera, ended.saturating_sub(MIN), ended, reason)
}

fn grid(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

fn no_gave_up() -> BTreeSet<(String, u64)> {
    BTreeSet::new()
}

/// Which of `names` hold a recap key.
fn holders(
    s: &MotionStore,
    names: &[&str],
    lists: &Lists,
    gave_up: &BTreeSet<(String, u64)>,
) -> Vec<String> {
    names
        .iter()
        .filter(|c| s.recap_key(c, lists, gave_up, NOW, WINDOW).is_some())
        .map(|c| (*c).to_owned())
        .collect()
}

#[test]
fn lists_on_leaves_out_cameras_that_are_not_on_the_grid() {
    let s = store(&[
        ev(1, "a", NOW - 5 * MIN, None),
        ev(2, "b", NOW - 5 * MIN, Some(NOW - 4 * MIN)),
        ev(3, "gone", NOW - 5 * MIN, None),
        ev(4, "gone2", NOW - 5 * MIN, Some(NOW - MIN)),
    ]);
    let on = s.lists_on(NOW, WINDOW, &grid(&["a", "b"]));
    assert_eq!((on.active, on.recent), (ids(&["a"]), ids(&["b"])));
    // The unfiltered lists still hold every camera the store knows.
    let all = s.lists(NOW, WINDOW);
    assert_eq!(all.active, ids(&["a", "gone"]));
    assert_eq!(all.recent, ids(&["gone2", "b"]));
    // An empty grid is no camera; the full registry is the unfiltered list.
    assert_eq!(s.lists_on(NOW, WINDOW, &grid(&[])), Lists::default());
    assert_eq!(
        s.lists_on(NOW, WINDOW, &grid(&["a", "b", "gone", "gone2"])),
        all
    );
}

#[test]
fn slots_go_only_to_cameras_that_can_hold_a_recap() {
    // Five cameras, newest end first: r0..r3 closed with `restart` (no recap), e0..e3 with `stopped`, and `off` not on the grid.
    let mut events = vec![closed_ev(100, "off", NOW - MIN, "stopped")];
    for (n, c) in ["r0", "r1", "r2", "r3"].iter().enumerate() {
        let n = i64::try_from(n).unwrap();
        events.push(closed_ev(
            10 + u64::try_from(n).unwrap(),
            c,
            NOW - 2 * MIN - n * 1_000,
            "restart",
        ));
    }
    for (n, c) in ["e0", "e1", "e2", "e3", "e4"].iter().enumerate() {
        let n = i64::try_from(n).unwrap();
        events.push(closed_ev(
            20 + u64::try_from(n).unwrap(),
            c,
            NOW - 3 * MIN - n * 1_000,
            "stopped",
        ));
    }
    let s = store(&events);
    let names = ["off", "r0", "r1", "r2", "r3", "e0", "e1", "e2", "e3", "e4"];
    let on_grid = grid(&names[1..]);
    let lists = s.lists_on(NOW, WINDOW, &on_grid);
    assert!(!lists.recent.contains(&"off".to_owned()));
    // Only the four newest eligible ones on the grid: e0..e3.
    assert_eq!(
        holders(&s, &names, &lists, &no_gave_up()),
        ids(&["e0", "e1", "e2", "e3"])
    );
    // A camera outside the lists never has a key, whatever it holds.
    assert_eq!(s.recap_key("off", &lists, &no_gave_up(), NOW, WINDOW), None);
}

#[test]
fn a_camera_given_up_on_takes_no_slot_and_the_next_one_takes_it() {
    let names = ["a", "b", "c", "d", "e"];
    let events: Vec<EventDto> = names
        .iter()
        .enumerate()
        .map(|(n, c)| {
            closed_ev(
                u64::try_from(n).unwrap() + 1,
                c,
                NOW - MIN - i64::try_from(n).unwrap() * 1_000,
                "stopped",
            )
        })
        .collect();
    let s = store(&events);
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(
        holders(&s, &names, &lists, &no_gave_up()),
        ids(&["a", "b", "c", "d"])
    );
    let mut gave_up = no_gave_up();
    gave_up.insert(("b".to_owned(), 2));
    assert_eq!(
        holders(&s, &names, &lists, &gave_up),
        ids(&["a", "c", "d", "e"])
    );
    // Given up on an older event of the camera: the camera's key is its latest event, which is not given up on.
    let mut older = no_gave_up();
    older.insert(("b".to_owned(), 1));
    assert_eq!(
        holders(&s, &names, &lists, &older),
        ids(&["a", "b", "c", "d"])
    );
    // Given up on a newer event closing makes the camera ask again for the new one.
    let mut s2 = s.clone();
    s2.apply(&closed_ev(50, "b", NOW - 30_000, "stopped"));
    let lists2 = s2.lists(NOW, WINDOW);
    assert_eq!(s2.recap_key("b", &lists2, &gave_up, NOW, WINDOW), Some(50));
}

#[test]
fn the_slots_keep_the_order_of_the_recent_list_among_the_cameras_that_can_hold_one() {
    let names = ["a", "b", "c", "d", "e", "f"];
    let events: Vec<EventDto> = names
        .iter()
        .enumerate()
        .map(|(n, c)| {
            closed_ev(
                u64::try_from(n).unwrap() + 1,
                c,
                NOW - MIN - i64::try_from(n).unwrap() * 1_000,
                "stopped",
            )
        })
        .collect();
    let s = store(&events);
    let lists = s.lists(NOW, WINDOW);
    // Pre-#617 behaviour for a registry in which every camera can hold one: the first four.
    assert_eq!(
        holders(&s, &names, &lists, &no_gave_up()),
        ids(&["a", "b", "c", "d"])
    );
}

fn page(events: Vec<EventDto>, next: Option<&str>) -> EventList {
    EventList {
        events,
        next_cursor: next.map(str::to_owned),
    }
}

#[test]
fn next_page_follows_the_cursor_up_to_the_bound() {
    assert_eq!(next_page(1, None), NextPage::Done);
    assert_eq!(next_page(1, Some("")), NextPage::Done);
    assert_eq!(
        next_page(LIST_MAX_PAGES, None),
        NextPage::Done,
        "the last allowed page was the last one"
    );
    for read in 1..LIST_MAX_PAGES {
        assert_eq!(
            next_page(read, Some("c")),
            NextPage::Read("c".to_owned()),
            "{read} pages read"
        );
    }
    // -1, exact and +1 around the bound.
    assert_eq!(
        next_page(LIST_MAX_PAGES - 1, Some("c")),
        NextPage::Read("c".to_owned())
    );
    assert_eq!(next_page(LIST_MAX_PAGES, Some("c")), NextPage::Capped);
    assert_eq!(next_page(LIST_MAX_PAGES + 1, Some("c")), NextPage::Capped);
    assert_eq!(next_page(u32::MAX, Some("c")), NextPage::Capped);
    // The cursor's own bound: 256 bytes go back, 257 end the listing as capped.
    let long = "x".repeat(MAX_CURSOR_BYTES);
    assert_eq!(next_page(1, Some(&long)), NextPage::Read(long.clone()));
    assert_eq!(next_page(1, Some(&format!("{long}x"))), NextPage::Capped);
    // Bytes, not characters.
    let wide = "é".repeat(MAX_CURSOR_BYTES / 2 + 1);
    assert_eq!(next_page(1, Some(&wide)), NextPage::Capped);
}

/// A busy site: 250 events of 25 cameras in three pages. Every camera loads, not just the first page's.
#[test]
fn a_listing_of_several_pages_loads_every_camera() {
    let all: Vec<EventDto> = (0..250_u64)
        .map(|n| {
            let camera = format!("cam-{}", n % 25);
            // Newest first, as the server lists them; every camera's newest event is on the first pages, the camera `late`
            // has its only event on the last page.
            let end = NOW - MIN - i64::try_from(n).unwrap() * 100;
            closed_ev(1000 - n, &camera, end, "stopped")
        })
        .chain(std::iter::once(closed_ev(
            5,
            "late",
            NOW - 2 * MIN,
            "stopped",
        )))
        .collect();
    let mut read = ListingRead::new();
    let mut chunks = all
        .chunks(100)
        .map(<[EventDto]>::to_vec)
        .collect::<Vec<_>>()
        .into_iter()
        .peekable();
    let mut cursor_n = 0;
    let mut next = NextPage::Read(String::new());
    while matches!(next, NextPage::Read(_)) {
        let chunk = chunks.next().unwrap();
        cursor_n += 1;
        let more = chunks.peek().is_some().then(|| format!("c{cursor_n}"));
        next = read.take(page(chunk, more.as_deref()));
    }
    assert_eq!(next, NextPage::Done);
    assert_eq!((read.pages(), read.capped()), (3, false));
    let mut s = MotionStore::new();
    s.apply_listing(&read.into_events(), false);
    assert_eq!(s.camera_count(), 26);
    assert_eq!(
        s.state("late", NOW, WINDOW),
        Motion::Recent,
        "the camera whose event is on the last page"
    );
}

/// A server that always has one more page: exactly `LIST_MAX_PAGES` are read, the rest load as idle and the read says so.
#[test]
fn a_listing_that_never_ends_stops_at_the_bound_and_says_so() {
    let mut read = ListingRead::new();
    let mut requests = 0_u32;
    let mut next = NextPage::Read(String::new());
    while matches!(next, NextPage::Read(_)) {
        requests += 1;
        let n = u64::from(requests);
        let events = (0..u64::from(LIST_LIMIT))
            .map(|i| closed_ev(n * 1000 + i, &format!("p{requests}"), NOW - MIN, "stopped"))
            .collect();
        next = read.take(page(events, Some("more")));
        assert!(
            requests <= LIST_MAX_PAGES,
            "never more requests than the bound"
        );
    }
    assert_eq!(next, NextPage::Capped);
    assert_eq!(requests, LIST_MAX_PAGES);
    assert!(read.capped());
    let mut s = MotionStore::new();
    s.apply_listing(&read.into_events(), false);
    // The camera of a page that was never read is idle.
    assert_eq!(
        s.state(&format!("p{}", LIST_MAX_PAGES + 1), NOW, WINDOW),
        Motion::Idle
    );
    assert_eq!(s.state("p1", NOW, WINDOW), Motion::Recent);
}

/// A server that answers more than it was asked for does not make the page hold more than the bound.
#[test]
fn a_page_with_more_events_than_the_bound_is_cut() {
    let bound = usize::try_from(LIST_MAX_PAGES * LIST_LIMIT).unwrap();
    let mut read = ListingRead::new();
    let events = (0..u64::try_from(bound + 50).unwrap())
        .map(|n| closed_ev(n, "a", NOW - MIN, "stopped"))
        .collect();
    read.take(page(events, None));
    assert_eq!(read.into_events().len(), bound);
}

#[test]
fn the_listing_query_has_a_cursor_only_after_the_first_page() {
    let mut read = ListingRead::new();
    let first = read.query(1_768_478_400_000).unwrap();
    assert_eq!(first, list_pairs(1_768_478_400_000).unwrap());
    assert_eq!(
        read.take(page(Vec::new(), Some("c1:ab"))),
        NextPage::Read("c1:ab".to_owned())
    );
    let next = read.query(1_768_478_400_000).unwrap();
    assert_eq!(next[..2], first[..]);
    assert_eq!(next[2], ("cursor", "c1:ab".to_owned()));
    assert_eq!(next.len(), 3);
    for (name, _) in &next {
        assert!(
            crate::api::ops::LIST_EVENTS
                .query
                .iter()
                .any(|q| q.name == *name)
        );
    }
    // A date that cannot be written is no query, on every call.
    let mut bad = ListingRead::new();
    assert_eq!(bad.query(i64::MIN), None);
    assert_eq!(bad.query(1_768_478_400_000).map(|p| p.len()), Some(2));
}

/// The server binds a cursor to the filter of the page that issued it, `from` included. Whatever the clock reads on later pages,
/// every page repeats the first page's pairs and adds only the cursor, passed back unchanged (#617 r1: page 2 was a `400`).
#[test]
fn every_page_of_a_listing_repeats_the_first_pages_query_whatever_the_clock_says() {
    let mut read = ListingRead::new();
    let t0 = 1_768_478_400_000_i64;
    let first = read.query(t0).unwrap();
    let cursors = ["c1:ab", "c2:cd/+=", "c3"];
    for (n, cursor) in cursors.iter().enumerate() {
        assert!(read.accept::<()>(Ok(page(Vec::new(), Some(cursor)))));
        // A different clock reading each page, forwards and backwards.
        let clock = t0 + 1 + i64::try_from(n).unwrap() * 7_919 - if n == 2 { 90_000 } else { 0 };
        let q = read.query(clock).unwrap();
        assert_eq!(q[..2], first[..], "page {}: from and limit", n + 2);
        assert_eq!(q.len(), 3, "page {}", n + 2);
        assert_eq!(q[2], ("cursor", (*cursor).to_owned()), "page {}", n + 2);
    }
}

#[test]
fn a_page_that_fails_after_two_good_ones_keeps_the_two() {
    let mut read = ListingRead::new();
    assert!(read.accept::<()>(Ok(page(
        vec![closed_ev(1, "a", NOW - MIN, "stopped")],
        Some("c1")
    ))));
    assert!(read.accept::<()>(Ok(page(
        vec![closed_ev(2, "b", NOW - MIN, "stopped")],
        Some("c2")
    ))));
    assert_eq!(read.warning(), None, "nothing is wrong yet");
    assert!(
        !read.accept::<&str>(Err("503")),
        "a failed page ends the read"
    );
    assert_eq!(read.pages(), 2);
    let warning = read.warning().unwrap();
    assert!(warning.contains("page 3"), "{warning}");
    let events = read.into_result().unwrap();
    assert_eq!(events.iter().map(|e| e.id).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn a_page_that_fails_second_names_page_two() {
    let mut read = ListingRead::new();
    assert!(read.accept::<()>(Ok(page(
        vec![closed_ev(1, "a", NOW - MIN, "stopped")],
        Some("c1")
    ))));
    assert!(!read.accept::<()>(Err(())));
    assert!(read.warning().unwrap().contains("page 2"));
    assert_eq!(read.into_result().unwrap().len(), 1);
}

#[test]
fn a_first_page_that_fails_applies_nothing_and_logs_nothing() {
    let mut read = ListingRead::new();
    assert!(!read.accept::<&str>(Err("401")));
    assert_eq!(read.pages(), 0);
    assert_eq!(read.warning(), None);
    assert_eq!(read.into_result(), None);
}

#[test]
fn a_listing_that_ended_well_has_events_and_no_warning() {
    let mut read = ListingRead::new();
    assert!(!read.accept::<()>(Ok(page(Vec::new(), None))));
    assert_eq!(read.warning(), None);
    // An empty listing is still a listing: the store is told, with nothing.
    assert_eq!(read.into_result(), Some(Vec::new()));
}

#[test]
fn the_bound_is_a_warning_and_a_complete_listing_is_not() {
    let mut read = ListingRead::new();
    let mut more = true;
    let mut n = 0_u32;
    while more {
        n += 1;
        more = read.accept::<()>(Ok(page(Vec::new(), Some("more"))));
    }
    assert_eq!(n, LIST_MAX_PAGES);
    assert!(
        read.warning()
            .unwrap()
            .contains("more events than the page reads")
    );
    assert!(read.capped());
}

#[test]
fn the_ledger_keeps_failures_and_the_cooldown_per_event_not_per_tile() {
    let mut l = RecapLedger::new();
    assert_eq!(l.ask("a", 1, 0), Ask::Now);
    assert_eq!(l.fail("a", 1, true, 1_000), Failure::Retry(RECAP_RETRY_MS));
    assert_eq!(l.failures("a", 1), 1);
    // The tile is gone and comes back 10 s later: still 20 s to wait, never a free ask.
    assert_eq!(l.ask("a", 1, 11_000), Ask::Wait(20_000));
    assert_eq!(
        l.ask("a", 1, 1_000 + u64::from(RECAP_RETRY_MS) - 1),
        Ask::Wait(1)
    );
    assert_eq!(l.ask("a", 1, 1_000 + u64::from(RECAP_RETRY_MS)), Ask::Now);
    // Another event of the camera and another camera are not affected.
    assert_eq!(l.ask("a", 2, 11_000), Ask::Now);
    assert_eq!(l.ask("b", 1, 11_000), Ask::Now);
    // The count carries on over tile lives: the ninth failure is the end.
    for failure in 2..=RECAP_RETRIES {
        assert_eq!(
            l.fail("a", 1, true, 100_000),
            Failure::Retry(RECAP_RETRY_MS),
            "failure {failure}"
        );
        assert_eq!(l.failures("a", 1), failure);
    }
    assert_eq!(l.fail("a", 1, true, 100_000), Failure::GaveUp);
    assert!(l.is_given_up("a", 1));
    assert_eq!(l.ask("a", 1, u64::MAX), Ask::Never);
    assert_eq!(l.gave_up(), &BTreeSet::from([("a".to_owned(), 1)]));
}

#[test]
fn a_final_refusal_gives_up_at_once_and_forever() {
    let mut l = RecapLedger::new();
    assert_eq!(l.fail("a", 1, false, 0), Failure::GaveUp);
    assert_eq!(l.ask("a", 1, 0), Ask::Never);
    assert_eq!(l.ask("a", 1, u64::MAX), Ask::Never);
    // Giving up on a retried event keeps it given up; a fetch that worked clears it.
    l.succeeded("a", 1);
    assert_eq!(l.ask("a", 1, 0), Ask::Now);
    assert!(l.is_empty());
    // A retried event that then worked starts clean: no failure carried over, no cooldown.
    l.fail("a", 2, true, 0);
    l.succeeded("a", 2);
    assert_eq!((l.ask("a", 2, 1), l.failures("a", 2)), (Ask::Now, 0));
    assert!(l.is_empty());
    l.fail("b", 2, true, 0);
    l.give_up("b", 2);
    assert_eq!((l.ask("b", 2, 0), l.failures("b", 2)), (Ask::Never, 0));
    l.succeeded("b", 2);
    assert!(l.is_empty());
}

/// The cooldown arithmetic does not overflow at the edge of the clock.
#[test]
fn the_ledger_does_not_overflow_at_the_edge_of_the_clock() {
    let mut l = RecapLedger::new();
    assert_eq!(
        l.fail("a", 1, true, u64::MAX),
        Failure::Retry(RECAP_RETRY_MS)
    );
    assert_eq!(l.ask("a", 1, u64::MAX), Ask::Now);
    assert_eq!(l.ask("a", 1, 0), Ask::Wait(u64::MAX));
}

#[test]
fn the_ledger_is_bounded_and_drops_the_least_recently_written_first() {
    let mut l = RecapLedger::new();
    let cap = u64::try_from(MAX_LEDGER_ENTRIES).unwrap();
    for id in 1..=cap {
        l.fail("a", id, true, 0);
    }
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    assert_eq!(
        l.ask("a", 1, 0),
        Ask::Wait(u64::from(RECAP_RETRY_MS)),
        "exactly at the cap nothing goes"
    );
    l.fail("a", cap + 1, true, 0);
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    assert_eq!(
        l.ask("a", 1, 0),
        Ask::Now,
        "one over: the least recently written went"
    );
    assert_eq!(l.ask("a", 2, 0), Ask::Wait(u64::from(RECAP_RETRY_MS)));
    // Given-up entries count against the same cap and go by the same order.
    for id in cap + 2..cap + 10 {
        l.give_up("b", id);
    }
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    assert_eq!(l.ask("a", 2, 0), Ask::Now);
    assert_eq!(
        l.ask("b", cap + 9, 0),
        Ask::Never,
        "the newest give-up is kept"
    );
}

/// A tile that leaves the top four and comes back keeps what it had learnt: `failures`, the cooldown and a give-up (#617).
#[test]
fn a_tile_leaving_and_re_entering_the_top_four_keeps_its_retry_state() {
    let names = ["a", "b", "c", "d", "e"];
    let base: Vec<EventDto> = names
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let n = i64::try_from(n).unwrap();
            closed_ev(
                u64::try_from(n).unwrap() + 1,
                c,
                NOW - MIN - n * 1_000,
                "stopped",
            )
        })
        .collect();
    let key = |s: &MotionStore, l: &RecapLedger, c: &str| {
        s.recap_key(c, &s.lists(NOW, WINDOW), l.gave_up(), NOW, WINDOW)
    };
    let mut ledger = RecapLedger::new();
    let without_z = store(&base);
    // `d` holds the fourth slot and its recap fails once, at monotonic 5 s.
    assert_eq!(key(&without_z, &ledger, "d"), Some(4));
    assert_eq!(
        ledger.fail("d", 4, true, 5_000),
        Failure::Retry(RECAP_RETRY_MS)
    );
    // A newer camera takes the front: `d` is the fifth and loses its key (the tile left the top four) ...
    let mut with_z = without_z.clone();
    with_z.apply(&closed_ev(9, "z", NOW - 100, "stopped"));
    assert_eq!(key(&with_z, &ledger, "d"), None);
    // ... and comes back when `z` is gone: the failure and the cooldown (from 5 s, 30 s long) are still there at 12 s.
    assert_eq!(key(&without_z, &ledger, "d"), Some(4), "re-entered");
    assert_eq!(ledger.ask("d", 4, 12_000), Ask::Wait(23_000));
    assert_eq!(ledger.failures("d", 4), 1);
    // The give-up survives too, and the freed slot goes to `e`.
    assert_eq!(ledger.fail("d", 4, false, 12_000), Failure::GaveUp);
    assert_eq!(key(&without_z, &ledger, "d"), None);
    assert_eq!(key(&without_z, &ledger, "e"), Some(5));
    // Out and back again: still given up, and still no slot.
    assert_eq!(key(&with_z, &ledger, "d"), None);
    assert_eq!(ledger.ask("d", 4, 99_000), Ask::Never);
    assert_eq!(key(&without_z, &ledger, "d"), None);
}

#[test]
fn data_recap_says_gave_up_only_for_a_tile_the_player_has_let_go_of() {
    use RecapStatus::{Failed, Loading, None as Nothing, Paused, Playing};
    let table = [
        (Nothing, false, "none"),
        (Nothing, true, "gave-up"),
        (Failed, false, "failed"),
        (Failed, true, "gave-up"),
        (Loading, false, "loading"),
        (Loading, true, "loading"),
        (Playing, false, "playing"),
        (Playing, true, "playing"),
        (Paused, false, "paused"),
        (Paused, true, "paused"),
    ];
    for (status, given_up, want) in table {
        assert_eq!(
            recap_attribute(status, given_up),
            want,
            "{status:?} {given_up}"
        );
    }
}

/// An event given up on that is still inside the recap window is the decision the ledger exists to keep: 1,024 later failures
/// (cooldowns) crowd out cooldowns, not it, and the failure just written is never the one dropped.
#[test]
fn a_give_up_in_the_window_survives_1024_later_failures() {
    let mut l = RecapLedger::new();
    // A long event that closed late has a LOW id; ids of the later failures are all higher.
    l.give_up("long", 5);
    for id in 100..100 + u64::try_from(MAX_LEDGER_ENTRIES).unwrap() {
        l.fail("a", id, true, 0);
        assert_eq!(l.ask("long", 5, 0), Ask::Never, "after the failure of {id}");
        assert_eq!(l.failures("a", id), 1, "the failure just written stays");
    }
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    // The cooldown dropped is the least recently written, not the lowest id of a give-up.
    assert_eq!(l.ask("a", 100, 0), Ask::Now);
    assert_eq!(l.ask("a", 101, 0), Ask::Wait(u64::from(RECAP_RETRY_MS)));
}

/// With nothing but give-ups, the least recently written goes, whatever its id, and never the one just written.
#[test]
fn give_ups_alone_are_dropped_least_recently_written_first() {
    let mut l = RecapLedger::new();
    let cap = u64::try_from(MAX_LEDGER_ENTRIES).unwrap();
    for n in 0..cap {
        l.give_up("a", 5_000 - n);
    }
    // The first written has the highest id (5,000): the lowest id is the newest.
    l.give_up("a", 1);
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    assert!(
        !l.is_given_up("a", 5_000),
        "the least recently written went"
    );
    assert!(l.is_given_up("a", 4_999));
    assert!(l.is_given_up("a", 1), "the entry just written stays");
    // A write of an existing key makes it the most recent: the next one over takes 4,998, not 4,999.
    l.give_up("a", 4_999);
    l.give_up("a", 2);
    assert!(l.is_given_up("a", 4_999));
    assert!(!l.is_given_up("a", 4_998));
}

#[test]
fn a_cooldown_goes_before_a_give_up_even_when_written_later() {
    let mut l = RecapLedger::new();
    let cap = u64::try_from(MAX_LEDGER_ENTRIES).unwrap();
    for id in 1..cap {
        l.give_up("g", id);
    }
    l.fail("c", 5_000, true, 0);
    l.fail("c", 5_001, true, 0);
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    assert_eq!(
        l.failures("c", 5_000),
        0,
        "the cooldown went, not a give-up"
    );
    assert!(l.is_given_up("g", 1));
    assert_eq!(l.failures("c", 5_001), 1);
}

#[test]
fn the_ledger_drops_the_entries_whose_event_left_the_window() {
    let mut l = RecapLedger::new();
    l.give_up("a", 1);
    l.give_up("a", 2);
    l.fail("a", 3, true, 0);
    l.fail("b", 3, true, 0);
    l.retain(|c, id| c == "a" && id == 2);
    assert!(!l.is_given_up("a", 1));
    assert!(l.is_given_up("a", 2));
    assert_eq!((l.failures("a", 3), l.failures("b", 3)), (0, 0));
    assert_eq!(l.len(), 1);
    assert_eq!(l.written.len(), 1, "the write order of what stays is kept");
    // The dropped ones leave nothing behind.
    l.retain(|_, _| false);
    assert!(l.is_empty());
    assert!(l.written.is_empty());
}

/// `data-recap` says `gave-up` only for a tile that can hold a recap. After a give-up a new event makes the tile active (red):
/// it has no recap loop and says nothing of the old give-up (#617 r1).
#[test]
fn only_a_recent_tile_reports_a_given_up_recap() {
    let gave_up = BTreeSet::from([("a".to_owned(), 1_u64)]);
    let none = no_gave_up();
    let closed = closed_ev(1, "a", NOW - 2 * MIN, "stopped");
    let mut s = store(&[closed]);
    let given_up =
        |s: &MotionStore, g: &BTreeSet<(String, u64)>, now| s.recap_given_up("a", g, now, WINDOW);
    assert!(given_up(&s, &gave_up, NOW), "recent, event given up");
    assert!(!given_up(&s, &none, NOW), "recent, not given up");
    assert!(
        !given_up(&s, &gave_up, NOW + 20 * MIN),
        "idle: the window passed"
    );
    // A new event opens: the tile is active.
    s.apply(&ev(2, "a", NOW - 1_000, None));
    assert_eq!(s.state("a", NOW, WINDOW), Motion::Active);
    assert!(
        !given_up(&s, &gave_up, NOW),
        "an active tile has no recap loop"
    );
    // It closes with a reason that gives no recap: recent again, but its recap event is still the old one.
    s.apply(&ev_reason(2, "a", NOW - 1_000, NOW - 500, "restart"));
    assert!(
        given_up(&s, &gave_up, NOW),
        "recent again, old event still the recap's"
    );
    assert!(!s.recap_given_up("nobody", &gave_up, NOW, WINDOW));
}

#[test]
fn a_ledger_entry_is_a_candidate_while_its_event_is_closed_and_inside_the_server_window() {
    let s = store(&[
        closed_ev(1, "a", NOW - MIN, "stopped"),
        ev(2, "b", NOW - MIN, None),
    ]);
    assert!(s.recap_candidate("a", 1, NOW));
    assert!(s.recap_candidate("a", 1, NOW + RECAP_WINDOW_FALLBACK_MS - MIN - 1));
    assert!(
        !s.recap_candidate("a", 1, NOW + RECAP_WINDOW_FALLBACK_MS - MIN),
        "exactly the window: not recent"
    );
    assert!(
        !s.recap_candidate("a", 2, NOW),
        "an event the store does not hold"
    );
    assert!(!s.recap_candidate("b", 2, NOW), "an open event");
    assert!(
        !s.recap_candidate("c", 1, NOW),
        "a camera the store does not hold"
    );
}

/// The holders worked out once agree with the key of every camera, which is what the tiles look up.
#[test]
fn the_holders_are_the_keys_of_every_camera() {
    let names = ["a", "b", "c", "d", "e", "f", "g"];
    let events: Vec<EventDto> = names
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let n = i64::try_from(n).unwrap();
            let reason = if n == 1 { "restart" } else { "stopped" };
            closed_ev(
                u64::try_from(n).unwrap() + 1,
                c,
                NOW - MIN - n * 1_000,
                reason,
            )
        })
        .collect();
    let s = store(&events);
    let lists = s.lists(NOW, WINDOW);
    let gave_up = BTreeSet::from([("c".to_owned(), 3_u64)]);
    let h = s.recap_holders(&lists, &gave_up, NOW, WINDOW);
    assert_eq!(h.len(), MAX_RECAP_TILES);
    assert_eq!(
        h.keys().map(String::as_str).collect::<Vec<_>>(),
        ["a", "d", "e", "f"]
    );
    for c in names {
        assert_eq!(
            s.recap_key(c, &lists, &gave_up, NOW, WINDOW),
            h.get(c).copied(),
            "{c}"
        );
    }
}

/// Cooldowns go by write order too, whatever their ids; a failure written again is the most recent.
#[test]
fn cooldowns_are_dropped_least_recently_written_first_whatever_their_ids() {
    let mut l = RecapLedger::new();
    let cap = u64::try_from(MAX_LEDGER_ENTRIES).unwrap();
    for n in 0..cap {
        l.fail("a", 5_000 - n, true, 0);
    }
    // Written again: now the most recent, with its second failure.
    l.fail("a", 5_000, true, 0);
    assert_eq!(l.failures("a", 5_000), 2);
    l.fail("a", 1, true, 0);
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    assert_eq!(l.failures("a", 4_999), 0, "the least recently written went");
    assert_eq!(l.failures("a", 5_000), 2, "the one written again stays");
    assert_eq!(l.failures("a", 1), 1, "the entry just written stays");
}

/// The server's recap window (#618): what the capabilities document says replaces the 600 s fallback for the recap key, the slots
/// and the ledger's candidates; unknown, zero and `None` are the fallback.
#[test]
fn the_server_recap_window_replaces_the_fallback() {
    let user_window = window_ms(120);
    let ended_ago = 20 * MIN;
    let mut s = store(&[ev(1, "a", NOW - ended_ago - MIN, Some(NOW - ended_ago))]);
    let key = |s: &MotionStore| {
        let lists = s.lists(NOW, user_window);
        s.recap_key("a", &lists, &BTreeSet::new(), NOW, user_window)
    };
    assert_eq!(s.recap_window_ms(), RECAP_WINDOW_FALLBACK_MS);
    assert_eq!(key(&s), None, "20 minutes is past the 600 s fallback");
    assert!(!s.recap_candidate("a", 1, NOW));
    // A server set longer: the amber tile now has a recap to ask for.
    s.set_recap_window_secs(Some(3600));
    assert_eq!(s.recap_window_ms(), 3_600_000);
    assert_eq!(key(&s), Some(1));
    assert!(s.recap_candidate("a", 1, NOW));
    // The window boundary is exclusive, in the server's seconds.
    s.set_recap_window_secs(Some(1200));
    assert_eq!(key(&s), None, "exactly the window: not recent");
    s.set_recap_window_secs(Some(1201));
    assert_eq!(key(&s), Some(1));
    // Not known, and a zero, are the fallback.
    for unknown in [None, Some(0)] {
        s.set_recap_window_secs(unknown);
        assert_eq!(s.recap_window_ms(), RECAP_WINDOW_FALLBACK_MS, "{unknown:?}");
        assert_eq!(key(&s), None, "{unknown:?}");
    }
}

/// A server set shorter than the fallback changes which tiles hold a recap slot: an event the server would refuse (`404`, final)
/// takes none, and the rule of #617 (only a tile that can hold a recap takes a slot) is kept.
#[test]
fn a_shorter_server_window_changes_which_tiles_hold_a_recap_slot() {
    let mut s = store(&[
        closed_ev(1, "a", NOW - 30_000, "stopped"),
        closed_ev(2, "b", NOW - 60_000, "stopped"),
        closed_ev(3, "c", NOW - 5 * MIN, "stopped"),
        closed_ev(4, "d", NOW - 6 * MIN, "stopped"),
        closed_ev(5, "e", NOW - 7 * MIN, "stopped"),
    ]);
    let holders = |s: &MotionStore| {
        let lists = s.lists(NOW, WINDOW);
        s.recap_holders(&lists, &BTreeSet::new(), NOW, WINDOW)
    };
    let fallback: Vec<_> = holders(&s).into_keys().collect();
    assert_eq!(fallback, ["a", "b", "c", "d"], "four slots, e has none");
    s.set_recap_window_secs(Some(120));
    let short: Vec<_> = holders(&s).into_keys().collect();
    assert_eq!(short, ["a", "b"], "c, d and e are past the server's window");
    // Their tiles are still amber (the user's window), only without a recap.
    assert_eq!(s.state("c", NOW, WINDOW), Motion::Recent);
    let lists = s.lists(NOW, WINDOW);
    assert_eq!(
        s.recap_key("c", &lists, &BTreeSet::new(), NOW, WINDOW),
        None
    );
    // A longer server window never goes past the user's: the shorter of the two wins.
    s.set_recap_window_secs(Some(3600));
    assert_eq!(s.recap_event("a", NOW, 10_000), None);
}

/// What a verdict does to the live grid (task #829, ADR 0017 section 7). The wait for a verdict has no clock here: the page ends
/// it with [`MotionStore::reveal`], so a test does too.
mod verdicts {
    use super::*;

    const REASONS: [&str; 4] = ["usual_motion", "streak", "light_change", "not_watched"];

    /// An event of camera `a`, open or closed as `stopped`.
    fn ev(id: u64, started: i64, ended: Option<i64>, verdict: Option<&str>) -> EventDto {
        EventDto {
            id,
            camera: "a".to_owned(),
            kind: "motion".to_owned(),
            sources: vec!["onvif".to_owned()],
            started_at: started,
            ended_at: ended,
            end_reason: ended.map(|_| "stopped".to_owned()),
            truncated: false,
            verdict: verdict.map(str::to_owned),
            filter_reason: (verdict == Some("filtered")).then(|| "streak".to_owned()),
        }
    }

    fn on(camera: &str, event: EventDto) -> EventDto {
        EventDto {
            camera: camera.to_owned(),
            ..event
        }
    }

    fn store(events: &[EventDto]) -> MotionStore {
        let mut s = MotionStore::new();
        for e in events {
            s.apply(e);
        }
        s
    }

    /// Everything a tile and the timeline take from the store for camera `a`: the state, the lists, the event the full-screen view
    /// starts at, the recap's event and the marks.
    type View = (Motion, Lists, Option<i64>, Option<u64>, Vec<u64>);

    fn view(s: &MotionStore) -> View {
        let lists = s.lists(NOW, WINDOW);
        (
            s.state("a", NOW, WINDOW),
            lists.clone(),
            s.fullscreen_start("a", NOW, WINDOW),
            s.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
            marks(s),
        )
    }

    fn marks(s: &MotionStore) -> Vec<u64> {
        s.markers("a", i64::MIN, i64::MAX, NOW)
            .iter()
            .map(|m| m.id)
            .collect()
    }

    fn state(s: &MotionStore) -> Motion {
        s.state("a", NOW, WINDOW)
    }

    fn recap(s: &MotionStore) -> Option<u64> {
        view(s).3
    }

    /// Every wire form of the verdict, from the listing: whether the event counts, and whether it has a recap once it is over.
    #[test]
    fn only_a_known_false_alarm_counts_for_nothing_and_what_is_judged_has_no_recap() {
        let table = [
            (None, None, true, true),
            (Some("none"), None, true, true),
            (Some("real"), None, true, true),
            (Some("pending"), None, true, false),
            (Some("new"), Some("streak"), true, true),
            (Some("filtered"), None, true, true),
            (Some("filtered"), Some("new"), true, true),
            (Some("filtered"), Some(REASONS[0]), false, false),
            (Some("filtered"), Some(REASONS[1]), false, false),
            (Some("filtered"), Some(REASONS[2]), false, false),
        ];
        for (verdict, reason, counts, has_recap) in table {
            for ended in [None, Some(NOW - MIN)] {
                let e = EventDto {
                    filter_reason: reason.map(str::to_owned),
                    ..ev(1, NOW - 2 * MIN, ended, verdict)
                };
                let s = store(&[e]);
                let name = format!("{verdict:?} {reason:?} {ended:?}");
                if !counts {
                    assert_eq!(view(&s), view(&MotionStore::new()), "{name}");
                    continue;
                }
                let (motion, lists, start, recap, marks) = view(&s);
                let a = vec!["a".to_owned()];
                if ended.is_none() {
                    assert_eq!((motion, lists.active), (Motion::Active, a), "{name}");
                    assert_eq!((start, recap), (None, None), "{name}");
                } else {
                    assert_eq!((motion, lists.recent), (Motion::Recent, a), "{name}");
                    assert_eq!(start, Some(NOW - 2 * MIN), "{name}");
                    assert_eq!(recap, has_recap.then_some(1), "{name}");
                }
                assert_eq!(marks, [1], "{name}");
            }
        }
    }

    /// The tile goes back to what it was, whatever it was, when the open or closed event that changed it becomes a false alarm, and
    /// reacts as for a new event when that is taken back.
    #[test]
    fn a_false_alarm_puts_the_tile_back_and_a_real_one_brings_it_forward_again() {
        let earlier: [(&str, Vec<EventDto>); 4] = [
            ("idle", vec![]),
            (
                "recent",
                vec![ev(1, NOW - 5 * MIN, Some(NOW - 4 * MIN), None)],
            ),
            ("active", vec![ev(1, NOW - 5 * MIN, None, Some("real"))]),
            (
                "over",
                vec![ev(1, NOW - 50 * MIN, Some(NOW - 40 * MIN), None)],
            ),
        ];
        for (name, before) in earlier {
            for ended in [None, Some(NOW - 1_000)] {
                let told = |verdict| ev(2, NOW - 2_000, ended, Some(verdict));
                let was = store(&before);
                let as_new = {
                    let mut s = was.clone();
                    s.take_live(&told("real"));
                    view(&s)
                };
                let mut s = was.clone();
                s.take_live(&told("pending"));
                s.reveal("a", 2);
                assert_ne!(view(&s), view(&was), "{name} {ended:?}: drawn");
                s.take_live(&told("filtered"));
                assert_eq!(view(&s), view(&was), "{name} {ended:?}: back");
                s.take_live(&told("real"));
                assert_eq!(view(&s), as_new, "{name} {ended:?}: forward");
            }
        }
    }

    /// Two events at once: the tile follows the real one.
    #[test]
    fn a_false_alarm_next_to_a_real_event_changes_nothing() {
        let real = ev(1, NOW - 9_000, None, Some("real"));
        let mut s = store(&[real.clone(), ev(2, NOW - 1_000, None, Some("filtered"))]);
        s.apply(&on("b", ev(3, NOW - 5_000, None, None)));
        assert_eq!(state(&s), Motion::Active);
        // The place goes by the real event's start, not by the false alarm's later one.
        assert_eq!(s.lists(NOW, WINDOW).active, ["b", "a"]);
        s.take_live(&ev(1, NOW - 9_000, Some(NOW - 6_000), Some("real")));
        assert_eq!((state(&s), recap(&s)), (Motion::Recent, Some(1)));
        // Nor does the end of the false alarm move the tile or its recap.
        s.take_live(&ev(2, NOW - 1_000, Some(NOW), Some("filtered")));
        s.apply(&on("b", ev(3, NOW - 5_000, Some(NOW - 4_000), None)));
        assert_eq!(s.lists(NOW, WINDOW).recent, ["b", "a"]);
        assert_eq!((recap(&s), marks(&s)), (Some(1), vec![1]));
    }

    /// A live event that is being judged does not touch the tile until its verdict or the end of the wait, whichever is first. The
    /// timeline has it at once.
    #[test]
    fn a_live_event_waits_for_its_verdict_or_the_end_of_the_wait() {
        let pending = ev(1, NOW - 1_000, None, Some("pending"));
        let told = |s: &mut MotionStore, e: &EventDto| s.take_live(e).waits;
        let mut s = MotionStore::new();
        assert!(told(&mut s, &pending));
        assert_eq!((state(&s), marks(&s)), (Motion::Idle, vec![1]));
        assert_eq!(s.lists(NOW, WINDOW), Lists::default());
        // More news of it while it waits starts no second wait and does not end this one, its end included.
        let closed = ev(1, NOW - 1_000, Some(NOW), Some("pending"));
        for again in [&pending, &closed] {
            assert!(!told(&mut s, again));
            assert_eq!(view(&s).0, Motion::Idle);
            assert_eq!(s.fullscreen_start("a", NOW, WINDOW), None);
        }
        s.reveal("a", 1);
        assert_eq!((state(&s), recap(&s)), (Motion::Recent, None));
        // Told after the wait: at once.
        assert!(!told(&mut s, &ev(1, NOW - 1_000, Some(NOW), Some("real"))));
        assert_eq!(recap(&s), Some(1));

        for (verdict, want) in [
            ("none", Motion::Active),
            ("real", Motion::Active),
            ("new", Motion::Active),
            ("filtered", Motion::Idle),
        ] {
            let mut s = MotionStore::new();
            assert!(told(&mut s, &pending));
            assert!(!told(&mut s, &ev(1, NOW - 1_000, None, Some(verdict))));
            assert_eq!(state(&s), want, "{verdict} within the wait");
            // The page's timer still ends the wait that is over.
            s.reveal("a", 1);
            assert_eq!(state(&s), want, "{verdict} after the timer");
        }
    }

    #[test]
    fn only_a_new_event_that_is_being_judged_waits() {
        for verdict in [
            None,
            Some("none"),
            Some("real"),
            Some("filtered"),
            Some("new"),
        ] {
            let mut s = MotionStore::new();
            assert!(
                !s.take_live(&ev(1, NOW - 1_000, None, verdict)).waits,
                "{verdict:?}"
            );
        }
        // The listing or the snapshot had it before: it is drawn already.
        let pending = ev(1, NOW - 1_000, None, Some("pending"));
        let mut s = store(std::slice::from_ref(&pending));
        assert!(!s.take_live(&pending).waits);
        assert_eq!(state(&s), Motion::Active);
        // An event that cannot be held asks for nothing.
        let nameless = on("", pending);
        assert_eq!(s.take_live(&nameless), Told::default());
        // Nor does the end of a wait for an event, or a camera, that is not held.
        let before = s.clone();
        s.reveal("a", 9);
        s.reveal("b", 1);
        assert_eq!(s, before);
    }

    /// A page that loads, or connects again, shows an event that is being judged without a wait; one that waits already waits on.
    #[test]
    fn a_snapshot_shows_what_is_being_judged_at_once_but_ends_no_wait() {
        let pending = ev(1, NOW - 1_000, None, Some("pending"));
        let snapshot = Step::Snapshot {
            open: vec![pending.clone()],
            requery: true,
        };
        let mut s = MotionStore::new();
        s.apply_step(&snapshot);
        assert_eq!(state(&s), Motion::Active);
        let mut s = MotionStore::new();
        s.take_live(&pending);
        s.apply_step(&snapshot);
        assert_eq!(state(&s), Motion::Idle);
        s.reveal("a", 1);
        assert_eq!(state(&s), Motion::Active);
        // The snapshot after a gap brings the verdict.
        s.apply_step(&Step::Snapshot {
            open: vec![ev(1, NOW - 1_000, None, Some("filtered"))],
            requery: true,
        });
        assert_eq!(state(&s), Motion::Idle);
    }

    /// The copies of one event come from the listing and the socket in any order: the end result is the same.
    #[test]
    fn the_copies_of_an_event_give_the_same_tile_in_every_order() {
        let start = NOW - 9_000;
        let end = Some(NOW - 3_000);
        let lives: [(&str, [EventDto; 4]); 2] = [
            (
                "ends as a false alarm",
                [
                    ev(1, start, None, Some("pending")),
                    ev(1, start, None, Some("filtered")),
                    ev(1, start, end, Some("filtered")),
                    ev(1, start, end, Some("pending")),
                ],
            ),
            (
                "turns out real after the close",
                [
                    ev(1, start, None, Some("pending")),
                    ev(1, start, None, Some("filtered")),
                    ev(1, start, end, Some("filtered")),
                    ev(1, start, end, Some("real")),
                ],
            ),
        ];
        for (name, copies) in lives {
            let want = if name.starts_with("ends") {
                view(&MotionStore::new())
            } else {
                view(&store(&copies[3..]))
            };
            let mut orders = 0;
            for a in 0..4 {
                for b in (0..4).filter(|b| *b != a) {
                    for c in (0..4).filter(|c| ![a, b].contains(c)) {
                        let order = [a, b, c, 6 - a - b - c];
                        let s = store(&order.map(|i| copies[i].clone()));
                        assert_eq!(view(&s), want, "{name} {order:?}");
                        orders += 1;
                    }
                }
            }
            assert_eq!(orders, 24);
        }
    }

    /// A server set back to an older store gives ids out again: the old event's verdict and end are not the new one's.
    #[test]
    fn an_id_given_out_again_is_a_new_event() {
        let mut s = store(&[ev(1, NOW - 5 * MIN, Some(NOW - 4 * MIN), Some("filtered"))]);
        let again = ev(1, NOW - 1_000, None, Some("pending"));
        assert!(s.take_live(&again).waits);
        s.reveal("a", 1);
        assert_eq!(state(&s), Motion::Active);
        assert_eq!(s.event_count("a"), 1);
    }

    /// Wind: more false alarms than a camera's events are held for do not push out the event that makes the camera recent.
    #[test]
    fn false_alarms_are_the_first_to_go_at_the_cap() {
        let real = ev(1, NOW - 9 * MIN, Some(NOW - 8 * MIN), None);
        let mut s = store(std::slice::from_ref(&real));
        for id in 2..100 {
            s.apply(&ev(id, NOW - MIN, Some(NOW), Some("filtered")));
        }
        assert_eq!(s.event_count("a"), MAX_EVENTS_PER_CAMERA);
        assert_eq!(view(&s), view(&store(&[real])));
        // An open false alarm goes before a closed event that counts, and after a closed false alarm.
        let mut s = store(&[ev(1, NOW - 9 * MIN, None, Some("filtered"))]);
        s.apply(&ev(2, NOW - MIN, Some(NOW), Some("filtered")));
        for id in 3..33 {
            s.apply(&ev(id, NOW - 9 * MIN, Some(NOW - 8 * MIN), None));
        }
        assert_eq!(s.event_count("a"), 32);
        s.apply(&ev(33, NOW - 9 * MIN, Some(NOW - 8 * MIN), None));
        assert!(s.recap_candidate("a", 3, NOW) && !s.recap_candidate("a", 2, NOW));
        let mut s = store(&[ev(1, NOW - 9 * MIN, None, Some("filtered"))]);
        for id in 2..34 {
            s.apply(&ev(id, NOW - 9 * MIN, Some(NOW - 8 * MIN), None));
        }
        assert_eq!(marks(&s).len(), 32, "every event that counts is held");
    }

    /// Four tiles hold a recap: one with only a false alarm, or one that is being judged, takes no slot.
    #[test]
    fn an_event_without_a_recap_takes_no_slot() {
        let mut s = MotionStore::new();
        let mut cameras: Vec<String> = Vec::new();
        for (n, verdict) in [
            None,
            Some("filtered"),
            Some("pending"),
            None,
            Some("real"),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let camera = format!("cam-{n}");
            let end = NOW - 1_000 * i64::try_from(n).unwrap();
            s.apply(&on(&camera, ev(1, end - 5_000, Some(end), verdict)));
            cameras.push(camera);
        }
        let lists = s.lists(NOW, WINDOW);
        assert_eq!(lists.recent, ["cam-0", "cam-2", "cam-3", "cam-4", "cam-5"]);
        let holders = s.recap_holders(&lists, &BTreeSet::new(), NOW, WINDOW);
        let held: Vec<&str> = holders.keys().map(String::as_str).collect();
        assert_eq!(held, ["cam-0", "cam-3", "cam-4", "cam-5"]);
        // A newer event that is being judged leaves the recap of the older one.
        s.take_live(&on("cam-0", ev(2, NOW - 500, Some(NOW), Some("pending"))));
        s.reveal("cam-0", 2);
        let key = |s: &MotionStore| s.recap_key("cam-0", &lists, &BTreeSet::new(), NOW, WINDOW);
        assert_eq!(key(&s), Some(1));
        s.take_live(&on("cam-0", ev(2, NOW - 500, Some(NOW), Some("none"))));
        assert_eq!(key(&s), Some(2));
    }

    /// The order the user sees: the false alarm's camera goes back to its place among the pinned and the registered ones.
    #[test]
    fn a_false_alarm_leaves_the_pinned_and_the_registry_order_alone() {
        let cameras: Vec<CameraDto> = ["x", "a", "y"].into_iter().map(cam).collect();
        let pinned = ["y".to_owned()];
        let order = |s: &MotionStore| motion_order(&cameras, s, NOW, WINDOW, &pinned);
        let mut s = MotionStore::new();
        assert_eq!(order(&s), [2, 0, 1]);
        s.take_live(&ev(1, NOW - 1_000, None, Some("pending")));
        assert_eq!(order(&s), [2, 0, 1], "it waits");
        s.reveal("a", 1);
        assert_eq!(order(&s), [1, 2, 0]);
        s.take_live(&ev(1, NOW - 1_000, None, Some("filtered")));
        assert_eq!(order(&s), [2, 0, 1]);
    }

    // ---- after a gap -----------------------------------------------------------------------------------------------------

    /// A verdict that was given while the socket was away: the listing has the event with it, or leaves the false alarm out.
    #[test]
    fn a_listing_after_a_gap_tells_what_the_events_became() {
        let closed = |id, verdict| ev(id, NOW - 9_000, Some(NOW - 5_000), Some(verdict));
        let mut s = store(&[
            closed(1, "pending"),
            closed(2, "pending"),
            closed(3, "filtered"),
            closed(4, "filtered"),
            closed(5, "none"),
            ev(6, NOW - 2_000, None, Some("pending")),
        ]);
        let asked = s.unjudged_closes();
        assert_eq!(
            asked,
            BTreeSet::from([1, 2]),
            "only what is over and not judged"
        );
        // Told after the listing was asked for, so the listing may not have it yet.
        s.apply(&closed(7, "pending"));
        let read = read_all(vec![closed(1, "real"), closed(3, "real")]);
        let omitted = s.take_listing(&read, &asked, true);
        assert_eq!(omitted, BTreeSet::from([2]));
        assert_eq!(marks(&s), [1, 2, 3, 5, 7, 6], "2 stays until it is known");
        s.take_false_alarms(&omitted, &read_all(vec![closed(2, "filtered")]));
        assert_eq!(marks(&s), [1, 3, 5, 7, 6]);
        assert_eq!(s.event_count("a"), 7, "the false alarms are still held");

        // Listed and still being judged, or judged by the socket while the listing was on its way: nothing to look up.
        let mut s = store(&[closed(1, "pending")]);
        let asked = s.unjudged_closes();
        let listed = read_all(vec![closed(1, "pending")]);
        assert_eq!(s.take_listing(&listed, &asked, true), BTreeSet::new());
        s.take_live(&closed(1, "real"));
        let none = read_all(vec![]);
        assert_eq!(s.take_listing(&none, &asked, true), BTreeSet::new());
        assert_eq!(marks(&s), [1]);

        // An event the listing calls open: the socket knows better once it has its snapshot, and only then.
        let open = read_all(vec![ev(1, NOW - 9_000, None, None)]);
        for (synced, count) in [(true, 0), (false, 1)] {
            let mut s = MotionStore::new();
            s.take_listing(&open, &BTreeSet::new(), synced);
            assert_eq!(s.event_count("a"), count, "synced: {synced}");
        }
    }

    fn list(events: Vec<EventDto>, next: Option<&str>) -> EventList {
        EventList {
            events,
            next_cursor: next.map(str::to_owned),
        }
    }

    fn read_all(events: Vec<EventDto>) -> ListingRead {
        let mut read = ListingRead::new();
        read.query(NOW).unwrap();
        read.take(list(events, None));
        read
    }

    /// Only a complete listing says that it leaves an event out. The pages of any other are taken, and nothing is looked up.
    #[test]
    fn a_capped_or_half_failed_listing_leaves_nothing_out() {
        let pending = ev(1, NOW - 9_000, Some(NOW - 5_000), Some("pending"));
        let other = ev(2, NOW - 9_000, Some(NOW - 5_000), None);
        let complete = read_all(vec![other.clone()]);
        let mut half = ListingRead::new();
        half.take(list(vec![other.clone()], Some("c")));
        half.accept(Err::<EventList, _>(()));
        let mut capped = ListingRead::new();
        for _ in 0..LIST_MAX_PAGES {
            capped.take(list(vec![other.clone()], Some("c")));
        }
        assert!(capped.capped());
        let mut failed = ListingRead::new();
        failed.accept(Err::<EventList, _>(()));
        for (name, read, marked, looked_up) in [
            ("complete", complete, vec![1, 2], vec![1]),
            ("half failed", half, vec![1, 2], vec![]),
            ("capped", capped, vec![1, 2], vec![]),
            ("failed", failed, vec![1], vec![]),
        ] {
            let mut s = store(std::slice::from_ref(&pending));
            let omitted = s.take_listing(&read, &s.unjudged_closes(), true);
            assert_eq!(omitted, BTreeSet::from_iter(looked_up), "{name}");
            assert_eq!(marks(&s), marked, "{name}");
        }
    }

    /// Doubt means shown: of the events looked up, only what the answer calls a false alarm leaves the tile.
    #[test]
    fn only_an_event_that_the_server_calls_a_false_alarm_leaves_the_tile() {
        let closed = |id, verdict| ev(id, NOW - 9_000, Some(NOW - 5_000), verdict);
        let filtered = closed(1, Some("filtered"));
        let another = EventDto {
            started_at: NOW - 90_000,
            ..filtered.clone()
        };
        let rows = [
            ("a false alarm", vec![filtered.clone()], false),
            ("not in the answer", vec![], true),
            ("a server without verdicts", vec![closed(1, None)], true),
            ("still judged", vec![closed(1, Some("pending"))], true),
            ("real by now", vec![closed(1, Some("real"))], true),
            ("another event with its id", vec![another], true),
            ("another camera's", vec![on("b", filtered)], true),
        ];
        for (name, answer, stays) in rows {
            let mut s = store(&[closed(1, Some("pending"))]);
            // Nothing else of the answer is taken.
            let answer = [answer, vec![closed(9, Some("filtered")), closed(8, None)]].concat();
            s.take_false_alarms(&BTreeSet::from([1]), &read_all(answer));
            assert_eq!(state(&s) == Motion::Recent, stays, "{name}");
            assert_eq!(marks(&s).is_empty(), !stays, "{name}");
            assert_eq!((s.event_count("a"), s.camera_count()), (1, 1), "{name}");
            let before = store(&[closed(1, Some("pending"))]);
            assert_eq!(
                s == before,
                stays,
                "{name}: an event that stays is as it was"
            );
        }
        // An event that was not looked up is left to the next listing.
        let mut s = store(&[closed(1, Some("pending")), closed(2, Some("pending"))]);
        let both = read_all(vec![
            closed(1, Some("filtered")),
            closed(2, Some("filtered")),
        ]);
        s.take_false_alarms(&BTreeSet::from([1]), &both);
        assert_eq!(marks(&s), [2]);
        // Judged real by the socket while the answer was on its way.
        let mut s = store(&[closed(1, Some("real"))]);
        let answer = read_all(vec![closed(1, Some("filtered"))]);
        s.take_false_alarms(&BTreeSet::from([1]), &answer);
        assert_eq!(marks(&s), [1]);
    }

    /// One more read, for the same time as the listing, and only when there is something to look up.
    #[test]
    fn the_false_alarms_are_asked_for_with_the_listings_own_query() {
        let mut read = ListingRead::new();
        let first = read.query(NOW).unwrap();
        read.take(list(vec![], None));
        assert_eq!(read.false_alarms(&BTreeSet::new()), None);
        let mut more = read.false_alarms(&BTreeSet::from([1])).unwrap();
        let mut want = first;
        want.push(("show", "filtered".to_owned()));
        assert_eq!(more.query(NOW + MIN).unwrap(), want);
        more.take(list(vec![], Some("c")));
        want.push(("cursor", "c".to_owned()));
        assert_eq!(more.query(NOW + MIN).unwrap(), want);
    }

    /// Only a listing that was read to its end says that an event is not in it.
    #[test]
    fn a_listing_is_complete_only_when_every_page_was_read() {
        let page = |next| list(vec![], next);
        let mut read = ListingRead::new();
        assert!(!read.complete(), "nothing read");
        read.take(page(Some("c")));
        assert!(!read.complete(), "more to read");
        let mut failed = read.clone();
        failed.accept(Err::<EventList, _>(()));
        assert!(!failed.complete(), "a page failed");
        read.take(page(None));
        assert!(read.complete());
        let mut failed = ListingRead::new();
        failed.accept(Err::<EventList, _>(()));
        assert!(!failed.complete(), "the first page failed");
        let mut capped = ListingRead::new();
        for _ in 0..LIST_MAX_PAGES {
            capped.take(page(Some("c")));
        }
        assert!(capped.capped() && !capped.complete(), "the bound");
    }

    // ---- when the recap is asked for ---------------------------------------------------------------------------------------

    /// The page is told once, by the message that gives the event a recap: its close, or a verdict after it.
    #[test]
    fn the_message_that_gives_an_event_a_recap_says_so_once() {
        let at = NOW - 9_000;
        let over = Some(NOW - 1_000);
        let mut s = MotionStore::new();
        let mut told = |ended, verdict| s.take_live(&ev(1, at, ended, verdict)).recap;
        assert!(!told(None, Some("pending")), "open");
        assert!(!told(over, Some("pending")), "being judged");
        assert!(!told(over, Some("filtered")), "a false alarm");
        assert!(told(over, Some("none")), "judged otherwise");
        assert!(!told(over, Some("none")), "no news");
        assert!(!told(over, Some("real")), "it had one");
        let mut s = store(&[ev(1, at, None, None)]);
        assert!(s.take_live(&ev(1, at, over, None)).recap, "the close");
        let restart = EventDto {
            end_reason: Some("restart".to_owned()),
            ..ev(2, at, over, None)
        };
        assert!(!s.take_live(&restart).recap, "no recap for this end");
    }

    #[test]
    fn the_first_ask_is_put_off_and_counts_as_no_failure() {
        let mut g = RecapLedger::new();
        g.defer("a", 1, 5_000);
        assert_eq!(g.ask("a", 1, 5_000), Ask::Wait(RECAP_SETTLE_MS));
        assert_eq!(g.ask("a", 1, 5_999), Ask::Wait(1));
        assert_eq!(g.ask("a", 1, 6_000), Ask::Now);
        assert_eq!(g.ask("a", 2, 5_000), Ask::Now, "another event");
        assert_eq!(g.failures("a", 1), 0);
        assert_eq!(g.fail("a", 1, true, 6_000), Failure::Retry(RECAP_RETRY_MS));
        assert_eq!(g.failures("a", 1), 1);
        // The wait after a failure is not cut short, only made longer near its end; the failure count is kept, and what was given
        // up on stays so.
        let retry = 6_000 + u64::from(RECAP_RETRY_MS);
        for (at, until) in [
            (7_000, retry),
            (retry - RECAP_SETTLE_MS, retry),
            (retry - 1, retry - 1 + RECAP_SETTLE_MS),
        ] {
            g.defer("a", 1, at);
            assert_eq!(g.ask("a", 1, at), Ask::Wait(until - at), "{at}");
        }
        assert_eq!(g.failures("a", 1), 1);
        g.give_up("a", 1);
        g.defer("a", 1, 8_000);
        assert_eq!(g.ask("a", 1, 8_000), Ask::Never);
        assert_eq!(g.len(), 1);
        // The bound holds, and those put off last are kept.
        for id in (0..2_000).rev() {
            g.defer("b", id, 0);
        }
        assert_eq!(g.len(), MAX_LEDGER_ENTRIES);
        for (id, kept) in [(0, true), (1_000, true), (1_999, false)] {
            assert_eq!(g.ask("b", id, 0) != Ask::Now, kept, "{id}");
        }
    }

    #[test]
    fn a_first_ask_that_was_put_off_shows_loading_and_a_failed_one_failed() {
        for (failures, want) in [
            (0, RecapStatus::Loading),
            (1, RecapStatus::Failed),
            (RECAP_RETRIES, RecapStatus::Failed),
        ] {
            assert_eq!(waiting_status(failures), want, "{failures}");
        }
    }
}
