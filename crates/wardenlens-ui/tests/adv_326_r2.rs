//! Adversary round 2 for #326: end-reason eligibility, the server's recap window, eviction by end, final refusals and the
//! recap slots, through the public API only. Synthetic values; no network, no clock (a fixed `NOW`, TEST-5).
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::BTreeSet;

use proptest::prelude::*;
use wardenlens_ui::api::types::EventDto;
use wardenlens_ui::event_stream::Step;
use wardenlens_ui::motion::{
    MAX_EVENTS_PER_CAMERA, MAX_RECAP_TILES, Motion, MotionStore, RECAP_RETRIES, RECAP_RETRY_MS,
    RECAP_WINDOW_FALLBACK_MS, recap_eligible, recap_is_asked_again, recap_retry_delay_ms,
    window_ms,
};
use wardenlens_ui::stream::plan::answer;
use wardenlens_ui::timeline::notice_for;

const NOW: i64 = 1_768_478_400_000;
const MIN: i64 = 60_000;
const WINDOW: i64 = 10 * MIN;

fn ev(id: u64, camera: &str, started: i64, ended: Option<i64>, reason: Option<&str>) -> EventDto {
    EventDto {
        id,
        camera: camera.to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: started,
        ended_at: ended,
        end_reason: reason.map(str::to_owned),
        truncated: false,
        verdict: None,
        filter_reason: None,
    }
}

fn closed(id: u64, camera: &str, started: i64, ended: i64, reason: &str) -> EventDto {
    ev(id, camera, started, Some(ended), Some(reason))
}

fn keyed(store: &MotionStore, cameras: &[&str], now: i64, window: i64) -> Vec<String> {
    let lists = store.lists(now, window);
    cameras
        .iter()
        .filter(|c| {
            store
                .recap_key(c, &lists, &BTreeSet::new(), now, window)
                .is_some()
        })
        .map(|c| (*c).to_owned())
        .collect()
}

// ---- the recap slots --------------------------------------------------------------------------------------------------

/// Four cameras whose latest event closed with `restart` (a service restart closes every open event that way, ADR 0007) are
/// amber with no recap (`data-recap="none"`: the server would not serve one). They still take all four recap slots, so a fifth
/// amber camera whose motion closed normally a minute earlier loops nothing although no tile holds a recap.
#[test]
fn an_amber_tile_without_a_recap_does_not_take_a_recap_slot() {
    let mut store = MotionStore::new();
    for (i, c) in ["r0", "r1", "r2", "r3"].iter().enumerate() {
        let i = i64::try_from(i).unwrap();
        store.apply(&closed(
            u64::try_from(i).unwrap(),
            c,
            NOW - 5 * MIN,
            NOW - MIN - i * 1000,
            "restart",
        ));
    }
    store.apply(&closed(10, "e", NOW - 4 * MIN, NOW - 2 * MIN, "stopped"));
    let cams = ["r0", "r1", "r2", "r3", "e"];
    for c in cams {
        assert_eq!(store.state(c, NOW, WINDOW), Motion::Recent, "{c}");
    }
    // None of the four restart cameras can hold a recap.
    let lists = store.lists(NOW, WINDOW);
    for c in &cams[..4] {
        assert_eq!(
            store.recap_key(c, &lists, &BTreeSet::new(), NOW, WINDOW),
            None,
            "{c}"
        );
    }
    assert_eq!(
        store.recap_key("e", &lists, &BTreeSet::new(), NOW, WINDOW),
        Some(10),
        "no tile holds a recap, yet the eligible camera gets no slot: {:?}",
        keyed(&store, &cams, NOW, WINDOW)
    );
}

/// A camera removed from the registry within the last two hours still has events in the listing. Its id is in
/// `lists.recent` (the grid ignores it: `tiles::order`), and it takes a recap slot that no tile can ever use.
#[test]
fn a_camera_that_is_not_on_the_grid_does_not_take_a_recap_slot() {
    let mut store = MotionStore::new();
    for (i, c) in ["gone0", "gone1", "gone2", "gone3"].iter().enumerate() {
        let i = i64::try_from(i).unwrap();
        store.apply(&closed(
            u64::try_from(i).unwrap(),
            c,
            NOW - 5 * MIN,
            NOW - MIN - i * 1000,
            "stopped",
        ));
    }
    store.apply(&closed(10, "yard", NOW - 4 * MIN, NOW - 2 * MIN, "stopped"));
    // The page builds the lists from the registry (#617): `yard` is the only camera on the grid.
    let grid: BTreeSet<String> = std::iter::once("yard".to_owned()).collect();
    let lists = store.lists_on(NOW, WINDOW, &grid);
    assert_eq!(
        store.recap_key("yard", &lists, &BTreeSet::new(), NOW, WINDOW),
        Some(10),
        "the only camera on the grid with recent motion loops nothing"
    );
}

/// Whatever arrives, at most four cameras ever hold a key, each is amber, and its key is an eligible event inside both windows.
#[test]
fn at_most_four_keys_each_for_an_amber_camera_and_an_eligible_event() {
    let reasons = [
        "stopped",
        "max_duration",
        "source_lost",
        "restart",
        "abandoned",
    ];
    let mut store = MotionStore::new();
    let mut id = 0_u64;
    for c in 0..12_i64 {
        for k in 0..5_i64 {
            id += 1;
            let end = NOW - (c * 5 + k) * 20_000;
            let reason = reasons[usize::try_from((c + k) % 5).unwrap()];
            store.apply(&closed(id, &format!("c{c}"), end - MIN, end, reason));
        }
    }
    store.apply(&ev(999, "c3", NOW - MIN, None, None));
    for window in [MIN, 5 * MIN, WINDOW, window_ms(120)] {
        let lists = store.lists(NOW, window);
        let mut count = 0;
        for c in 0..12 {
            let name = format!("c{c}");
            if let Some(key) = store.recap_key(&name, &lists, &BTreeSet::new(), NOW, window) {
                count += 1;
                assert_eq!(store.state(&name, NOW, window), Motion::Recent);
                let e = store.recap_event(&name, NOW, window).unwrap();
                assert_eq!(e.id, key);
                assert!(NOW - e.ended_at < window.min(RECAP_WINDOW_FALLBACK_MS));
            }
        }
        assert!(count <= MAX_RECAP_TILES, "{count} keys at window {window}");
    }
}

// ---- eligibility ------------------------------------------------------------------------------------------------------

/// An event's end and its reason are final together: an `abandoned` close is not made eligible by a later message that calls
/// it `stopped`, and a `stopped` close is not made ineligible by a later `restart` copy.
#[test]
fn the_reason_of_a_close_is_as_final_as_its_end() {
    let mut store = MotionStore::new();
    store.apply(&closed(1, "a", NOW - 5 * MIN, NOW - 4 * MIN, "abandoned"));
    store.apply(&closed(1, "a", NOW - 5 * MIN, NOW - 4 * MIN, "stopped"));
    assert_eq!(store.recap_event("a", NOW, WINDOW), None);
    store.apply(&closed(2, "b", NOW - 5 * MIN, NOW - 4 * MIN, "stopped"));
    store.apply(&closed(2, "b", NOW - 5 * MIN, NOW - 3 * MIN, "restart"));
    let e = store.recap_event("b", NOW, WINDOW).unwrap();
    assert_eq!((e.id, e.ended_at), (2, NOW - 4 * MIN));
}

/// A close with no reason (a malformed message; ADR 0007 sets both together) or an empty or differently cased reason is not
/// eligible; an open event never is.
#[test]
fn a_missing_or_odd_reason_is_not_eligible() {
    for reason in [
        None,
        Some(""),
        Some("Stopped"),
        Some(" stopped"),
        Some("stopped\0"),
    ] {
        assert!(!recap_eligible(reason), "{reason:?}");
        let mut store = MotionStore::new();
        store.apply(&ev(1, "a", NOW - 5 * MIN, Some(NOW - 4 * MIN), reason));
        assert_eq!(store.state("a", NOW, WINDOW), Motion::Recent);
        assert_eq!(store.recap_event("a", NOW, WINDOW), None, "{reason:?}");
    }
    let mut store = MotionStore::new();
    store.apply(&ev(1, "a", NOW - 5 * MIN, None, Some("stopped")));
    assert_eq!(store.recap_event("a", NOW, WINDOW), None);
}

/// The open event that closes over the socket carries its reason: an `opened` then a `closed stopped` through the step path is
/// keyed; the same through `closed restart` is not.
#[test]
fn a_close_over_the_socket_carries_eligibility() {
    for (reason, want) in [("stopped", Some(7)), ("restart", None)] {
        let mut store = MotionStore::new();
        store.apply_step(&Step::Snapshot {
            open: vec![ev(7, "a", NOW - 3 * MIN, None, None)],
            requery: false,
        });
        assert_eq!(store.state("a", NOW, WINDOW), Motion::Active);
        store.apply_step(&Step::Event(closed(
            7,
            "a",
            NOW - 3 * MIN,
            NOW - MIN,
            reason,
        )));
        let lists = store.lists(NOW, WINDOW);
        assert_eq!(
            store.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
            want,
            "{reason}"
        );
    }
}

// ---- the server's window ----------------------------------------------------------------------------------------------

/// The key holds still while time passes inside both windows (no fetch per tick) and goes exactly at the shorter window.
#[test]
fn the_key_is_stable_across_ticks_and_ends_at_the_shorter_window() {
    let end = NOW - MIN;
    let store = {
        let mut s = MotionStore::new();
        s.apply(&closed(5, "a", end - MIN, end, "stopped"));
        s
    };
    for minutes in [1_u32, 5, 10, 11, 30, 120] {
        let window = window_ms(minutes);
        let limit = window.min(RECAP_WINDOW_FALLBACK_MS);
        for now in [end, end + 1, end + limit - 1, end + limit, end + limit + 1] {
            let lists = store.lists(now, window);
            let want = (now - end < limit).then_some(5);
            assert_eq!(
                store.recap_key("a", &lists, &BTreeSet::new(), now, window),
                want,
                "{minutes} min, {} ms after the end",
                now - end
            );
        }
    }
}

/// An end ahead of the browser's clock (the server a little ahead) is recent and keyed, not a negative age that fails.
#[test]
fn an_end_ahead_of_the_clock_is_keyed() {
    let mut store = MotionStore::new();
    store.apply(&closed(1, "a", NOW, NOW + 5_000, "stopped"));
    let lists = store.lists(NOW, WINDOW);
    assert_eq!(
        store.recap_key("a", &lists, &BTreeSet::new(), NOW, WINDOW),
        Some(1)
    );
    assert_eq!(store.fullscreen_start("a", NOW, WINDOW), Some(NOW));
}

/// Extreme clocks and ends do not overflow.
#[test]
fn extreme_times_do_not_panic() {
    let mut store = MotionStore::new();
    store.apply(&closed(1, "a", i64::MIN, i64::MIN, "stopped"));
    store.apply(&closed(2, "b", i64::MAX, i64::MAX, "stopped"));
    store.apply(&ev(3, "c", i64::MAX, None, None));
    for now in [i64::MIN, -1, 0, NOW, i64::MAX] {
        for window in [1, WINDOW, i64::MAX] {
            let lists = store.lists(now, window);
            for c in ["a", "b", "c"] {
                let _ = store.recap_key(c, &lists, &BTreeSet::new(), now, window);
                let _ = store.fullscreen_start(c, now, window);
                let _ = store.markers(c, i64::MIN, i64::MAX, now);
            }
        }
    }
}

// ---- eviction by end --------------------------------------------------------------------------------------------------

/// At the per-camera cap, the closed event with the oldest end goes, whatever its start or id; an open event stays while a
/// closed one is held.
#[test]
fn eviction_takes_the_oldest_end_and_spares_open_events() {
    let mut store = MotionStore::new();
    // An open event that started long ago.
    store.apply(&ev(1000, "a", NOW - 100 * MIN, None, None));
    // Closed events whose ids and starts run against their ends.
    let total = u64::try_from(MAX_EVENTS_PER_CAMERA).unwrap() + 5;
    for n in 0..total {
        let i = i64::try_from(n).unwrap();
        store.apply(&closed(
            n + 1,
            "a",
            NOW - 60 * MIN + i,
            NOW - 50 * MIN + i * 1000,
            "stopped",
        ));
    }
    assert_eq!(store.event_count("a"), MAX_EVENTS_PER_CAMERA);
    assert_eq!(store.state("a", NOW, WINDOW), Motion::Active);
    let markers = store.markers("a", i64::MIN, i64::MAX, NOW);
    assert!(
        markers.iter().any(|m| m.id == 1000),
        "the open event was evicted"
    );
    // The survivors are the closed events with the latest ends: ids 7.. (6 evicted: 5 over, plus room for the open one).
    let mut closed_ids: Vec<u64> = markers
        .iter()
        .map(|m| m.id)
        .filter(|&id| id != 1000)
        .collect();
    closed_ids.sort_unstable();
    let want: Vec<u64> =
        (total - (u64::try_from(MAX_EVENTS_PER_CAMERA).unwrap() - 1) + 1..=total).collect();
    assert_eq!(closed_ids, want);
}

// ---- final refusals ---------------------------------------------------------------------------------------------------

/// Every status a recap can come back with, through the page's own `answer` and `notice_for`: a 404 of either code, a 403, a
/// 400, a 413, a 422 and an unknown 4xx are final; 425 is asked again; a 5xx and a 429 are asked again. A 401 ends the
/// session (the page leaves), so its notice does not matter.
#[test]
fn every_recap_status_is_classified() {
    for (status, code, retry) in [
        (404, Some("not_found"), false),
        (404, Some("no_qualifying_event"), false),
        (403, Some("forbidden"), false),
        (400, Some("invalid_kind"), false),
        (413, None, false),
        (418, None, false),
        (422, Some("unsupported"), false),
        (425, None, true),
        (425, Some("whatever"), true),
        (429, None, true),
        (500, None, true),
        (502, None, true),
        (503, Some("busy"), true),
        (504, None, true),
    ] {
        for retry_after in [None, Some(5), Some(u32::MAX)] {
            let notice = notice_for(status, code, answer(status, code, retry_after));
            assert_eq!(
                recap_is_asked_again(notice),
                retry,
                "{status} {code:?} {retry_after:?}: {notice:?}"
            );
        }
    }
    // The ask-again schedule: eight waits of thirty seconds, then nothing; never a zero wait.
    assert_eq!(recap_retry_delay_ms(0), None);
    for n in 1..=RECAP_RETRIES {
        assert_eq!(recap_retry_delay_ms(n), Some(RECAP_RETRY_MS));
    }
    assert_eq!(recap_retry_delay_ms(RECAP_RETRIES + 1), None);
    assert_eq!(recap_retry_delay_ms(u32::MAX), None);
    // The full-screen player's text for a 425 says "not ready", not "cannot be played".
    let text = notice_for(425, None, answer(425, None, None))
        .text()
        .unwrap();
    assert!(text.contains("not ready"), "{text}");
}

// ---- a naive oracle for the recap event --------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Ev {
    camera: u8,
    start: i64,
    end: Option<i64>,
    reason: u8,
}

const REASONS: [&str; 6] = [
    "stopped",
    "max_duration",
    "source_lost",
    "restart",
    "abandoned",
    "other",
];

fn arb_ev() -> impl Strategy<Value = Ev> {
    (0_u8..4, -40_i64..2, prop::option::of(0_i64..30), 0_u8..6).prop_map(
        |(camera, start_min, len_min, reason)| Ev {
            camera,
            start: NOW + start_min * MIN,
            end: len_min.map(|l| NOW + start_min * MIN + l * 20_000),
            reason,
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Within the caps, the recap event is the latest eligible closed event (end, then id) inside the shorter window.
    #[test]
    fn recap_event_matches_a_naive_oracle(
        raw in prop::collection::vec(arb_ev(), 0..28),
        window_min in 1_u32..121,
    ) {
        let window = window_ms(window_min);
        let mut store = MotionStore::new();
        for (i, e) in raw.iter().enumerate() {
            let id = u64::try_from(i).unwrap();
            let reason = e.end.map(|_| REASONS[usize::from(e.reason)]);
            store.apply(&ev(id, &format!("c{}", e.camera), e.start, e.end, reason));
        }
        for c in 0..4_u8 {
            let want = raw
                .iter()
                .enumerate()
                .filter(|(_, e)| e.camera == c && e.end.is_some() && e.reason < 3)
                .map(|(i, e)| (e.end.unwrap(), u64::try_from(i).unwrap()))
                .max()
                .filter(|(end, _)| NOW - end < window.min(RECAP_WINDOW_FALLBACK_MS))
                .map(|(_, id)| id);
            let got = store.recap_event(&format!("c{c}"), NOW, window).map(|e| e.id);
            prop_assert_eq!(got, want, "camera {}", c);
        }
    }
}
