//! Adversary round 1 for #326: the motion store, its ordering and its bounds (`wardenlens_ui::motion`), through the public
//! API only. Synthetic values; no network, no clock (a fixed `NOW`, TEST-5).
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use wardenlens_ui::api::types::{CameraDto, EventDto, ModelDto, Preferences, StreamsDto};
use wardenlens_ui::event_stream::Step;
use wardenlens_ui::motion::{
    MAX_CAMERA_ID_BYTES, MAX_CAMERAS, MAX_EVENTS_PER_CAMERA, MAX_RECAP_TILES, Motion, MotionStore,
    is_recent, list_pairs, motion_order, recap_speed, window_ms,
};
use wardenlens_ui::tiles::GridPrefs;

const NOW: i64 = 1_768_478_400_000;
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
        event_source: wardenlens_ui::api::types::EventSourceState::None,
        connection: None,
    }
}

fn s(list: &[&str]) -> Vec<String> {
    list.iter().map(|x| (*x).to_owned()).collect()
}

// ---- eviction must not change what the tile shows ---------------------------------------------------------------------

/// A long event (a motion event that spans many short `person` events inside it) starts first and ends last. At the
/// per-camera cap, eviction picks "closed, then oldest start", which is exactly that long event: the one whose end makes the
/// camera recent. The camera's latest event ended a minute ago, so the tile must be amber.
#[test]
fn eviction_keeps_the_event_that_ended_last() {
    let mut store = MotionStore::new();
    // The long event: started an hour ago, ended a minute ago.
    store.apply(&ev(1, "a", NOW - 60 * MIN, Some(NOW - MIN)));
    // 32 short events inside it, all ended more than a window ago.
    for n in 0..32_i64 {
        let start = NOW - 59 * MIN + n * 30_000;
        store.apply(&ev(
            u64::try_from(n).unwrap() + 2,
            "a",
            start,
            Some(start + 10_000),
        ));
    }
    assert_eq!(store.event_count("a"), MAX_EVENTS_PER_CAMERA);
    assert_eq!(
        store.state("a", NOW, WINDOW),
        Motion::Recent,
        "the latest end is a minute ago, but the event that carried it was evicted"
    );
    assert_eq!(store.recent_event("a", NOW, WINDOW).map(|e| e.id), Some(1));
    assert_eq!(
        store.fullscreen_start("a", NOW, WINDOW),
        Some(NOW - 60 * MIN)
    );
}

/// The same set of events in the listing's order (newest first by start) gives the same verdict as in time order.
#[test]
fn eviction_keeps_the_latest_end_in_the_listing_order_too() {
    let mut events = vec![ev(1, "a", NOW - 60 * MIN, Some(NOW - MIN))];
    for n in 0..32_i64 {
        let start = NOW - 59 * MIN + n * 30_000;
        events.push(ev(
            u64::try_from(n).unwrap() + 2,
            "a",
            start,
            Some(start + 10_000),
        ));
    }
    let mut newest_first = events.clone();
    newest_first.sort_by_key(|e| std::cmp::Reverse(e.started_at));
    let mut a = MotionStore::new();
    a.apply_listing(&events, false);
    let mut b = MotionStore::new();
    b.apply_listing(&newest_first, false);
    assert_eq!(a.state("a", NOW, WINDOW), b.state("a", NOW, WINDOW));
    // And both must be recent: the camera's last motion ended a minute ago.
    assert_eq!(b.state("a", NOW, WINDOW), Motion::Recent);
}

// ---- window boundary ----------------------------------------------------------------------------------------------------

#[test]
fn the_window_boundary_for_every_allowed_preference() {
    for minutes in [1_u32, 2, 10, 60, 119, 120] {
        let w = window_ms(minutes);
        assert_eq!(w, i64::from(minutes) * MIN);
        let mut store = MotionStore::new();
        store.apply(&ev(1, "a", NOW - w - MIN, Some(NOW - w)));
        assert_eq!(
            store.state("a", NOW, w),
            Motion::Idle,
            "exactly {minutes} min"
        );
        assert_eq!(
            store.state("a", NOW - 1, w),
            Motion::Recent,
            "{minutes} min - 1 ms"
        );
        assert_eq!(store.recent_event("a", NOW, w), None);
        assert_eq!(store.fullscreen_start("a", NOW, w), None);
        assert_eq!(store.lists(NOW, w).recent, Vec::<String>::new());
        assert_eq!(store.lists(NOW - 1, w).recent, s(&["a"]));
    }
    // Out of range is clamped, 0 is the default.
    assert_eq!(window_ms(121), 120 * MIN);
    assert_eq!(window_ms(u32::MAX), 120 * MIN);
    assert_eq!(window_ms(0), 10 * MIN);
    assert_eq!(recap_speed(9), 8);
    assert_eq!(recap_speed(u32::MAX), 8);
    assert_eq!(recap_speed(0), 2);
    assert_eq!(recap_speed(1), 1);
    // The predicate itself at -1, exact, +1.
    assert!(is_recent(NOW - WINDOW + 1, NOW, WINDOW));
    assert!(!is_recent(NOW - WINDOW, NOW, WINDOW));
    assert!(!is_recent(NOW - WINDOW - 1, NOW, WINDOW));
}

#[test]
fn grid_prefs_take_the_window_and_speed_from_preferences_clamped() {
    let p = Preferences {
        grid_max: 8,
        recap_speed: 200,
        recent_motion_minutes: 10_000,
        tile_min_height: 180,
        tile_min_width: 320,
    };
    let g = GridPrefs::from_preferences(&p);
    assert_eq!((g.recent_window_ms, g.recap_speed), (120 * MIN, 8));
}

// ---- state, lists and order agree --------------------------------------------------------------------------------------

fn names(cameras: &[CameraDto], order: &[usize]) -> Vec<String> {
    order.iter().map(|i| cameras[*i].id.clone()).collect()
}

#[test]
fn the_tile_order_puts_active_then_recent_then_pinned_then_registry() {
    let cameras: Vec<CameraDto> = ["r1", "idle", "act", "r2", "gone"]
        .iter()
        .map(|c| cam(c))
        .collect();
    let mut store = MotionStore::new();
    store.apply(&ev(1, "act", NOW - MIN, None));
    store.apply(&ev(2, "r1", NOW - 5 * MIN, Some(NOW - 2 * MIN)));
    store.apply(&ev(3, "r2", NOW - 5 * MIN, Some(NOW - 4 * MIN)));
    // A camera outside the registry with motion changes nothing.
    store.apply(&ev(4, "ghost", NOW - MIN, None));
    // "gone" had motion longer ago than the window.
    store.apply(&ev(5, "gone", NOW - 50 * MIN, Some(NOW - 40 * MIN)));
    let o = motion_order(&cameras, &store, NOW, WINDOW, &[]);
    assert_eq!(names(&cameras, &o), s(&["act", "r1", "r2", "idle", "gone"]));
    let o = motion_order(&cameras, &store, NOW, WINDOW, &s(&["gone", "act", "nope"]));
    assert_eq!(names(&cameras, &o), s(&["act", "r1", "r2", "gone", "idle"]));
    // Exactly one window after r2's end it is back at its registry place.
    let at = NOW - 4 * MIN + WINDOW;
    let o = motion_order(&cameras, &store, at, WINDOW, &[]);
    assert_eq!(names(&cameras, &o), s(&["act", "r1", "idle", "r2", "gone"]));
    // One ms earlier it is still recent.
    let o = motion_order(&cameras, &store, at - 1, WINDOW, &[]);
    assert_eq!(names(&cameras, &o), s(&["act", "r1", "r2", "idle", "gone"]));
}

/// The order is a permutation of the registry for any store.
#[test]
fn the_order_is_always_a_permutation() {
    let cameras: Vec<CameraDto> = (0..20).map(|i| cam(&format!("c{i}"))).collect();
    let mut store = MotionStore::new();
    for i in 0..20_u64 {
        let c = format!("c{}", (i * 7) % 23);
        let end = if i % 3 == 0 {
            None
        } else {
            Some(NOW - i64::try_from(i).unwrap() * MIN)
        };
        store.apply(&ev(i, &c, NOW - 30 * MIN, end));
    }
    let mut o = motion_order(&cameras, &store, NOW, WINDOW, &s(&["c1", "c1", "c19"]));
    o.sort_unstable();
    assert_eq!(o, (0..20).collect::<Vec<_>>());
}

// ---- recap keys and the full-screen start ------------------------------------------------------------------------------

#[test]
fn only_the_first_four_recent_cameras_get_a_key_and_never_an_active_one() {
    let mut store = MotionStore::new();
    for i in 0..6_i64 {
        let c = format!("c{i}");
        store.apply(&ev(
            u64::try_from(i).unwrap(),
            &c,
            NOW - 9 * MIN,
            Some(NOW - (i + 1) * 1000),
        ));
    }
    // c0 also has an older open event: active.
    store.apply(&ev(100, "c0", NOW - 20 * MIN, None));
    let lists = store.lists(NOW, WINDOW);
    assert_eq!(lists.active, s(&["c0"]));
    assert_eq!(lists.recent, s(&["c1", "c2", "c3", "c4", "c5"]));
    let keyed: Vec<String> = (0..6)
        .map(|i| format!("c{i}"))
        .filter(|c| {
            store
                .recap_key(c, &lists, &BTreeSet::new(), NOW, WINDOW)
                .is_some()
        })
        .collect();
    assert_eq!(keyed.len(), MAX_RECAP_TILES);
    assert_eq!(keyed, s(&["c1", "c2", "c3", "c4"]));
    assert_eq!(store.fullscreen_start("c0", NOW, WINDOW), None);
    assert_eq!(
        store.fullscreen_start("c1", NOW, WINDOW),
        Some(NOW - 9 * MIN)
    );
}

/// The recap key is the event with the latest end even when an older-started event ended later.
#[test]
fn the_recap_key_is_the_latest_end_not_the_latest_start() {
    let mut store = MotionStore::new();
    store.apply(&ev(1, "a", NOW - 8 * MIN, Some(NOW - MIN)));
    store.apply(&ev(2, "a", NOW - 5 * MIN, Some(NOW - 4 * MIN)));
    let lists = store.lists(NOW, WINDOW);
    assert_eq!(
        store.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
        Some(1)
    );
    assert_eq!(
        store.fullscreen_start("a", NOW, WINDOW),
        Some(NOW - 8 * MIN)
    );
}

// ---- snapshot and listing merge ----------------------------------------------------------------------------------------

/// An open event whose `closed` was missed during a disconnect: the next snapshot does not list it, so it is dropped and the
/// page asks for a listing; the listing (synced) closes it and the tile is amber, never red for ever.
#[test]
fn a_missed_close_is_repaired_by_snapshot_and_relisting() {
    let mut store = MotionStore::new();
    let step = Step::Snapshot {
        open: vec![ev(1, "a", NOW - 3 * MIN, None)],
        requery: false,
    };
    assert!(!store.apply_step(&step));
    assert_eq!(store.state("a", NOW, WINDOW), Motion::Active);
    // Reconnect: the snapshot no longer lists event 1.
    let relist = store.apply_step(&Step::Snapshot {
        open: vec![],
        requery: true,
    });
    assert!(relist);
    assert_eq!(store.state("a", NOW, WINDOW), Motion::Idle);
    // The relisting (synced) carries the close and a still-open stale copy of another event.
    store.apply_listing(
        &[
            ev(1, "a", NOW - 3 * MIN, Some(NOW - 2 * MIN)),
            ev(2, "b", NOW - MIN, None),
        ],
        true,
    );
    assert_eq!(store.state("a", NOW, WINDOW), Motion::Recent);
    assert_eq!(store.state("b", NOW, WINDOW), Motion::Idle);
    // A replayed `opened` never reopens it.
    store.apply_step(&Step::Event(ev(1, "a", NOW - 3 * MIN, None)));
    assert_eq!(store.state("a", NOW, WINDOW), Motion::Recent);
    // A snapshot that lists a closed event as open does not reopen it either, and drops nothing.
    let relist = store.apply_step(&Step::Snapshot {
        open: vec![ev(1, "a", NOW - 3 * MIN, None)],
        requery: false,
    });
    assert!(!relist);
    assert_eq!(store.state("a", NOW, WINDOW), Motion::Recent);
}

/// A snapshot keeps an open event it lists, even when the listing arrives later calling it open (not synced).
#[test]
fn an_unsynced_listing_takes_open_events_and_the_snapshot_drops_stale_ones() {
    let mut store = MotionStore::new();
    store.apply_listing(
        &[ev(1, "a", NOW - MIN, None), ev(2, "b", NOW - MIN, None)],
        false,
    );
    assert_eq!(store.lists(NOW, WINDOW).active, s(&["a", "b"]));
    let relist = store.apply_snapshot(&[ev(2, "b", NOW - MIN, None)]);
    assert!(relist);
    assert_eq!(store.lists(NOW, WINDOW).active, s(&["b"]));
    assert_eq!(store.camera_count(), 1);
}

// ---- bounds ------------------------------------------------------------------------------------------------------------

#[test]
fn camera_id_length_is_bounded_in_bytes_with_multibyte_ids() {
    let mut store = MotionStore::new();
    // 128 bytes of 4-byte characters: held. 129 bytes (one more ASCII byte): not held.
    let exact: String = "\u{1F600}".repeat(MAX_CAMERA_ID_BYTES / 4);
    assert_eq!(exact.len(), MAX_CAMERA_ID_BYTES);
    assert!(store.apply(&ev(1, &exact, NOW, None)));
    let over = format!("{exact}x");
    assert!(!store.apply(&ev(2, &over, NOW, None)));
    assert!(!store.apply(&ev(3, "", NOW, None)));
    assert_eq!(store.state(&over, NOW, WINDOW), Motion::Idle);
    assert_eq!(store.state(&exact, NOW, WINDOW), Motion::Active);
    // NUL, RTL and combining characters are just ids.
    for odd in ["a\0b", "\u{202E}cam", "e\u{301}"] {
        assert!(store.apply(&ev(9, odd, NOW - MIN, Some(NOW - 1))));
        assert_eq!(store.state(odd, NOW, WINDOW), Motion::Recent);
    }
}

#[test]
fn the_camera_cap_at_minus_one_exact_and_plus_one() {
    let mut store = MotionStore::new();
    for n in 0..MAX_CAMERAS - 1 {
        assert!(store.apply(&ev(1, &format!("c{n}"), NOW, Some(NOW))));
    }
    assert!(store.apply(&ev(1, "last", NOW, Some(NOW))));
    assert_eq!(store.camera_count(), MAX_CAMERAS);
    assert!(!store.apply(&ev(1, "over", NOW, None)));
    // A known camera still takes events at the cap.
    assert!(store.apply(&ev(2, "last", NOW, None)));
    assert_eq!(store.state("last", NOW, WINDOW), Motion::Active);
}

#[test]
fn list_pairs_survive_extreme_clocks() {
    // Never panics; a clock that cannot be written gives `None`.
    let _ = list_pairs(i64::MIN);
    let _ = list_pairs(i64::MAX);
    let p = list_pairs(NOW).expect("writable");
    assert!(p.iter().any(|(k, _)| *k == "from"));
    assert!(p.iter().any(|(k, v)| *k == "limit" && v == "100"));
}

// ---- an independent oracle ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Ev {
    id: u64,
    camera: u8,
    start: i64,
    end: Option<i64>,
    /// Also delivered as an `opened` copy, before or after the closed one.
    open_copy: Option<bool>,
}

fn arb_ev() -> impl Strategy<Value = Ev> {
    (
        0_u8..5,
        -30_i64..5,
        prop::option::of(0_i64..20),
        prop::option::of(any::<bool>()),
    )
        .prop_map(|(camera, start_min, len_min, open_copy)| Ev {
            id: 0,
            camera,
            start: NOW + start_min * MIN,
            end: len_min.map(|l| NOW + start_min * MIN + l * MIN - 30_000),
            open_copy,
        })
}

/// The naive rule: Active iff some event is open; else Recent iff max end within the window.
fn oracle(events: &[Ev], camera: u8, now: i64, window: i64) -> Motion {
    let mine: Vec<&Ev> = events.iter().filter(|e| e.camera == camera).collect();
    if mine.iter().any(|e| e.end.is_none()) {
        return Motion::Active;
    }
    match mine.iter().filter_map(|e| e.end).max() {
        Some(end) if now - end < window => Motion::Recent,
        _ => Motion::Idle,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Within the caps, state and lists equal the naive rule in every arrival order, with `opened` copies before or after
    /// the close.
    #[test]
    fn state_and_lists_match_a_naive_oracle_in_any_arrival_order(
        raw in prop::collection::vec(arb_ev(), 0..30),
        shuffle in any::<u64>(),
        window_min in 1_i64..30,
    ) {
        let events: Vec<Ev> = raw.into_iter().enumerate().map(|(i, mut e)| { e.id = u64::try_from(i).unwrap(); e }).collect();
        let mut msgs: Vec<EventDto> = Vec::new();
        for e in &events {
            let cam = format!("c{}", e.camera);
            match (e.end, e.open_copy) {
                (Some(_), Some(true)) => {
                    msgs.push(ev(e.id, &cam, e.start, None));
                    msgs.push(ev(e.id, &cam, e.start, e.end));
                }
                (Some(_), Some(false)) => {
                    msgs.push(ev(e.id, &cam, e.start, e.end));
                    msgs.push(ev(e.id, &cam, e.start, None));
                }
                _ => msgs.push(ev(e.id, &cam, e.start, e.end)),
            }
        }
        // A deterministic shuffle that keeps each event's own messages in order.
        let mut keyed: Vec<(u64, usize, EventDto)> = msgs
            .into_iter()
            .enumerate()
            .map(|(i, m)| ((m.id.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ shuffle), i, m))
            .collect();
        keyed.sort_by_key(|(k, i, _)| (*k, *i));
        let mut store = MotionStore::new();
        for (_, _, m) in &keyed {
            prop_assert!(store.apply(m));
        }
        let window = window_min * MIN;
        let mut want_active: Vec<(std::cmp::Reverse<i64>, String)> = Vec::new();
        let mut want_recent: Vec<(std::cmp::Reverse<i64>, String)> = Vec::new();
        for c in 0..5_u8 {
            let name = format!("c{c}");
            let want = oracle(&events, c, NOW, window);
            prop_assert_eq!(store.state(&name, NOW, window), want, "camera {}", c);
            let mine: Vec<&Ev> = events.iter().filter(|e| e.camera == c).collect();
            match want {
                Motion::Active => want_active.push((std::cmp::Reverse(mine.iter().filter(|e| e.end.is_none()).map(|e| e.start).max().unwrap()), name)),
                Motion::Recent => want_recent.push((std::cmp::Reverse(mine.iter().filter_map(|e| e.end).max().unwrap()), name)),
                Motion::Idle => {}
            }
        }
        want_active.sort();
        want_recent.sort();
        let lists = store.lists(NOW, window);
        prop_assert_eq!(lists.active, want_active.into_iter().map(|(_, c)| c).collect::<Vec<_>>());
        prop_assert_eq!(lists.recent, want_recent.into_iter().map(|(_, c)| c).collect::<Vec<_>>());
    }

    /// Past the per-camera cap (ADR 0007 section 1: kinds are not merged, so a long `motion` event overlaps many short
    /// `person` events): a long event that started first and ended last inside the window, and 32 or more shorter events
    /// that started after it and ended before the window, in any arrival order. The camera is Recent (the oracle) and its
    /// full-screen view starts at the long event.
    #[test]
    fn past_the_cap_the_latest_end_still_decides(
        long_start in 60_i64..120,
        long_end in 0_i64..9,
        shorts in prop::collection::vec((0_i64..1_000, 1_i64..60), 32..60),
        shuffle in any::<u64>(),
    ) {
        let long = (NOW - long_start * MIN, Some(NOW - long_end * MIN - 1));
        let mut evs: BTreeMap<u64, (i64, Option<i64>)> = BTreeMap::new();
        evs.insert(0, long);
        let span = (long_start - 12) * MIN; // short events start in (long start, now - 12 min)
        for (i, (pos, len_s)) in shorts.iter().enumerate() {
            let s0 = NOW - long_start * MIN + 1 + pos * span / 1_000;
            evs.insert(u64::try_from(i).unwrap() + 1, (s0, Some(s0 + len_s * 1_000)));
        }
        let mut order: Vec<u64> = evs.keys().copied().collect();
        order.sort_by_key(|id| id.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ shuffle);
        let mut store = MotionStore::new();
        for id in &order {
            let (st, en) = evs[id];
            store.apply(&ev(*id, "a", st, en));
        }
        let as_ev: Vec<Ev> = evs.iter().map(|(id, (st, en))| Ev { id: *id, camera: 0, start: *st, end: *en, open_copy: None }).collect();
        prop_assert_eq!(oracle(&as_ev, 0, NOW, WINDOW), Motion::Recent);
        prop_assert_eq!(store.state("a", NOW, WINDOW), Motion::Recent);
        prop_assert_eq!(store.fullscreen_start("a", NOW, WINDOW), Some(long.0));
    }
}

// ---- timeline markers ---------------------------------------------------------------------------------------------------

/// The full-screen timeline renders `markers` through a keyed `<For>` whose key is `(start, end, window start, window
/// end)` (`recorded.rs`, `PlaybackBar`). Kinds are never merged (ADR 0007 section 1), so a `motion` and a `person` event
/// opened by the same notification are two events with the same start, and while open both end at `now`. Their keys then
/// collide, and tachys' keyed list (an `IndexSet` of keys next to a `Vec` of rendered rows) desynchronises: a marker is
/// lost or left behind on the next tick. The pairs that feed the key must be distinct for distinct events.
#[test]
fn simultaneous_events_of_two_kinds_give_distinct_marker_keys() {
    let mut store = MotionStore::new();
    let mut person = ev(2, "a", NOW - 2 * MIN, None);
    person.kind = "person".to_owned();
    store.apply(&ev(1, "a", NOW - 2 * MIN, None));
    store.apply(&person);
    assert_eq!(store.event_count("a"), 2);
    let marks = store.markers("a", NOW - 60 * MIN, NOW, NOW);
    assert_eq!(marks.len(), 2);
    let mut keys = marks.clone();
    keys.dedup();
    assert_eq!(keys.len(), marks.len(), "two events, one key: {marks:?}");
}
