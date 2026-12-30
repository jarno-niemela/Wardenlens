//! Adversary round 1 for #618: the page reads `limits.recap_window_secs` from the capabilities document and the motion store
//! uses it for the recap key, the recap slots (#617) and `recap_candidate`. Public API only; synthetic values, no network,
//! no clock.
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

use serde_json::{Value, json};
use wardenlens_ui::api::types::EventDto;
use wardenlens_ui::motion::{
    MAX_RECAP_TILES, MotionStore, RECAP_WINDOW_FALLBACK_MS, RecapLedger, window_ms,
};
use wardenlens_ui::stream::capabilities::{
    Capabilities, MAX_RECAP_WINDOW_SECS, MIN_RECAP_WINDOW_SECS,
};

const NOW: i64 = 1_768_478_400_000;
const SEC: i64 = 1_000;

fn closed(id: u64, camera: &str, started: i64, ended: i64) -> EventDto {
    EventDto {
        id,
        camera: camera.to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: started,
        ended_at: Some(ended),
        end_reason: Some("stopped".to_owned()),
        truncated: false,
        verdict: None,
        filter_reason: None,
    }
}

fn doc_with(window: &str) -> Value {
    let text = format!(
        r#"{{"transports":["ws"],"recommended":"ws","limits":{{"live_streams_per_connection":4,"recap_window_secs":{window}}}}}"#
    );
    serde_json::from_str(&text).expect("test document parses")
}

// ---- parsing ------------------------------------------------------------------------------------------------------------

/// Every hostile spelling a broken or foreign server could send: only a JSON integer from 60 (the server's own floor, #724) to 3600 is a window, and a bad
/// window never spoils the neighbouring `live_streams_per_connection`.
#[test]
fn only_an_integer_from_60_to_3600_is_a_window_whatever_the_spelling() {
    let table: &[(&str, Option<u32>)] = &[
        ("1", None),
        ("59", None),
        ("60", Some(60)),
        ("600", Some(600)),
        ("3600", Some(3600)),
        ("0", None),
        ("-0", None),
        ("-1", None),
        ("3601", None),
        ("4294967295", None),
        ("4294967296", None),
        ("4294967896", None), // 600 + 2^32: a truncating cast would read 600
        ("18446744073709551615", None),
        ("18446744073709551616", None),
        ("-9223372036854775808", None),
        ("600.0", None),
        ("600.5", None),
        ("1e3", None),
        ("6e2", None),
        ("1E3", None),
        ("0.0", None),
        ("-0.0", None),
        ("1e308", None),
        ("\"600\"", None),
        ("\" 600\"", None),
        ("\"\"", None),
        ("null", None),
        ("true", None),
        ("false", None),
        ("[600]", None),
        ("[]", None),
        ("{\"secs\":600}", None),
        ("{}", None),
        ("[[[[[[[[[[600]]]]]]]]]]", None),
    ];
    for (spelling, want) in table {
        let known = Capabilities::from_value(&doc_with(spelling));
        assert_eq!(
            known.recap_window_secs, *want,
            "recap_window_secs: {spelling}"
        );
        assert_eq!(
            known.live_streams_per_connection,
            Some(4),
            "a bad window spoils the sub-cap: {spelling}"
        );
    }
}

/// Values in the wrong place are not the window: at the top level, under another key, in a `limits` that is not an object.
#[test]
fn the_window_is_read_only_from_limits_recap_window_secs() {
    let misplaced = [
        json!({ "recap_window_secs": 120 }),
        json!({ "limits": [ { "recap_window_secs": 120 } ] }),
        json!({ "limits": { "limits": { "recap_window_secs": 120 } } }),
        json!({ "limits": { "recap_window": 120 } }),
        json!({ "limits": { "Recap_Window_Secs": 120 } }),
        json!({ "limits": { "recap_window_secs ": 120 } }),
        json!({ "limits": "recap_window_secs=120" }),
        json!({ "limits": null }),
        json!([{ "limits": { "recap_window_secs": 120 } }]),
        json!(120),
        json!(null),
        json!({}),
    ];
    for doc in misplaced {
        assert_eq!(
            Capabilities::from_value(&doc).recap_window_secs,
            None,
            "{doc}"
        );
    }
    assert_eq!(
        Capabilities::from_value(&json!({ "limits": { "recap_window_secs": 120 } }))
            .recap_window_secs,
        Some(120),
        "a document with only the window"
    );
}

/// No value the parser lets through is above the documented cap or below the server's own floor (60, #724).
#[test]
fn every_accepted_window_is_inside_the_cap() {
    for n in (0_u64..=4000).chain([u64::from(u32::MAX), u64::MAX]) {
        let got = Capabilities::from_value(&json!({ "limits": { "recap_window_secs": n } }))
            .recap_window_secs;
        match got {
            Some(s) => {
                assert!(
                    (MIN_RECAP_WINDOW_SECS..=MAX_RECAP_WINDOW_SECS).contains(&s),
                    "{n} read as {s}"
                );
                assert_eq!(u64::from(s), n);
            }
            None => assert!(
                n < u64::from(MIN_RECAP_WINDOW_SECS) || n > u64::from(MAX_RECAP_WINDOW_SECS),
                "{n} refused"
            ),
        }
    }
}

// ---- the store's window -------------------------------------------------------------------------------------------------

/// The store's window: unknown is the fallback; a zero is unknown; any `u32` (the type allows more than the parser lets
/// through) gives exact milliseconds with no overflow; going back to `None` restores the fallback.
#[test]
fn the_store_window_is_exact_for_every_u32_and_falls_back_on_none_and_zero() {
    let mut store = MotionStore::new();
    assert_eq!(store.recap_window_ms(), RECAP_WINDOW_FALLBACK_MS);
    assert_eq!(RECAP_WINDOW_FALLBACK_MS, 600_000);
    for secs in [1_u32, 59, 60, 600, 3600, 3601, u32::MAX] {
        store.set_recap_window_secs(Some(secs));
        assert_eq!(store.recap_window_ms(), i64::from(secs) * 1000, "{secs}");
    }
    store.set_recap_window_secs(Some(0));
    assert_eq!(store.recap_window_ms(), RECAP_WINDOW_FALLBACK_MS);
    store.set_recap_window_secs(Some(120));
    store.set_recap_window_secs(None);
    assert_eq!(store.recap_window_ms(), RECAP_WINDOW_FALLBACK_MS);
}

/// The window round-trips from the document into the store the way `live.rs` wires it, for every hostile spelling: the store
/// window is either the server's (exactly) or the fallback, never anything else.
#[test]
fn document_to_store_gives_the_server_window_or_the_fallback() {
    for (spelling, want_ms) in [
        ("120", 120_000),
        ("3600", 3_600_000),
        ("60", 60_000),
        ("59", RECAP_WINDOW_FALLBACK_MS),
        ("1", RECAP_WINDOW_FALLBACK_MS),
        ("0", RECAP_WINDOW_FALLBACK_MS),
        ("3601", RECAP_WINDOW_FALLBACK_MS),
        ("-5", RECAP_WINDOW_FALLBACK_MS),
        ("120.0", RECAP_WINDOW_FALLBACK_MS),
        ("null", RECAP_WINDOW_FALLBACK_MS),
    ] {
        let known = Capabilities::from_value(&doc_with(spelling));
        let mut store = MotionStore::new();
        store.set_recap_window_secs(known.recap_window_secs);
        assert_eq!(store.recap_window_ms(), want_ms, "{spelling}");
    }
    let mut store = MotionStore::new();
    store.set_recap_window_secs(Capabilities::NONE.recap_window_secs);
    assert_eq!(
        store.recap_window_ms(),
        RECAP_WINDOW_FALLBACK_MS,
        "a failed fetch"
    );
}

/// Extreme clocks and ends with the widest window the type allows: nothing panics (overflow checks are on in test builds),
/// and an end in the future still counts as recent, as it did with the constant.
#[test]
fn extreme_times_with_the_widest_window_never_panic() {
    for secs in [None, Some(1_u32), Some(3600), Some(u32::MAX)] {
        for (end, now) in [
            (i64::MIN + 1, i64::MAX),
            (i64::MAX - 1, i64::MIN + 1),
            (0, i64::MAX),
            (i64::MAX - 1, i64::MAX),
            (NOW, NOW),
        ] {
            let mut store = MotionStore::new();
            store.set_recap_window_secs(secs);
            let start = end.saturating_sub(1);
            store.apply(&closed(1, "c", start, end));
            for window in [1, window_ms(10), window_ms(120), i64::MAX] {
                let _ = store.recap_event("c", now, window);
                let lists = store.lists(now, window);
                let _ = store.recap_holders(&lists, &BTreeSet::new(), now, window);
            }
            let _ = store.recap_candidate("c", 1, now);
        }
    }
}

// ---- edges: the key and the candidate agree ------------------------------------------------------------------------------

/// For several server windows, around both edges (the server's and the user's): `recap_event` has a key exactly when the
/// event is inside both windows (exclusive, like the constant was), and `recap_candidate` agrees with the server window.
#[test]
fn the_key_and_the_candidate_share_the_server_edge() {
    let end = NOW - 3 * 3600 * SEC;
    for secs in [1_u32, 60, 120, 599, 600, 601, 1800, 3600] {
        let mut store = MotionStore::new();
        store.set_recap_window_secs(Some(secs));
        assert!(store.apply(&closed(7, "c", end - 10 * SEC, end)));
        let server = i64::from(secs) * SEC;
        for minutes in [1_u32, 10, 60, 120] {
            let user = window_ms(minutes);
            let limit = user.min(server);
            for now in [end, end + 1, end + limit - 1, end + limit, end + limit + 1] {
                let want = now - end < limit;
                assert_eq!(
                    store.recap_event("c", now, user).is_some(),
                    want,
                    "key: secs {secs} user {minutes} min, {} ms after the end",
                    now - end
                );
                let lists = store.lists(now, user);
                let key = store.recap_key("c", &lists, &BTreeSet::new(), now, user);
                assert_eq!(key.is_some(), want, "slot: secs {secs} user {minutes} min");
            }
            for now in [end + server - 1, end + server, end + server + 1] {
                assert_eq!(
                    store.recap_candidate("c", 7, now),
                    now - end < server,
                    "candidate: secs {secs}, {} ms after the end",
                    now - end
                );
                // Whenever there is a key, the event is also a candidate (the ledger never drops a key's entry).
                if store.recap_event("c", now, user).is_some() {
                    assert!(store.recap_candidate("c", 7, now));
                }
            }
        }
    }
}

// ---- timing: a window that arrives late ----------------------------------------------------------------------------------

/// The page computes slots with the fallback until the document answers; the answer must recompute everything from the same
/// store, with no memory of the fallback: a longer window gives slots to older events, a shorter one takes them away, and
/// going back to unknown restores the fallback result exactly.
#[test]
fn a_late_window_recomputes_slots_and_candidates_both_ways() {
    let user = window_ms(120);
    let mut store = MotionStore::new();
    // Ends at 30 s, 5 min, 15 min, 45 min, 90 min ago.
    let ages = [
        30 * SEC,
        5 * 60 * SEC,
        15 * 60 * SEC,
        45 * 60 * SEC,
        90 * 60 * SEC,
    ];
    let cams = ["a", "b", "c", "d", "e"];
    for (i, (cam, age)) in cams.iter().zip(ages).enumerate() {
        let id = u64::try_from(i).unwrap() + 1;
        assert!(store.apply(&closed(id, cam, NOW - age - SEC, NOW - age)));
    }
    let keyed = |s: &MotionStore| -> Vec<&str> {
        let lists = s.lists(NOW, user);
        let h = s.recap_holders(&lists, &BTreeSet::new(), NOW, user);
        cams.iter()
            .copied()
            .filter(|c| h.contains_key(*c))
            .collect()
    };
    let before = store.clone();
    assert_eq!(keyed(&store), ["a", "b"], "fallback: 600 s");

    store.set_recap_window_secs(Some(3600));
    assert_eq!(keyed(&store), ["a", "b", "c", "d"], "server says 3600 s");
    assert!(store.recap_candidate("d", 4, NOW));
    assert!(!store.recap_candidate("e", 5, NOW));

    store.set_recap_window_secs(Some(60));
    assert_eq!(keyed(&store), ["a"], "server says 60 s");
    assert!(!store.recap_candidate("b", 2, NOW));

    store.set_recap_window_secs(None);
    assert_eq!(keyed(&store), ["a", "b"]);
    assert_eq!(
        store, before,
        "back to unknown is the store before any answer"
    );
}

/// The ledger is pruned with the store's window (`live.rs` retains with `recap_candidate`): after a shorter server window
/// arrives, entries outside it are dropped; after a longer one, entries the fallback would drop are kept.
#[test]
fn the_ledger_is_pruned_with_the_server_window() {
    let mut store = MotionStore::new();
    assert!(store.apply(&closed(1, "near", NOW - 40 * SEC, NOW - 30 * SEC)));
    assert!(store.apply(&closed(2, "mid", NOW - 300 * SEC, NOW - 290 * SEC)));
    assert!(store.apply(&closed(3, "far", NOW - 2000 * SEC, NOW - 1900 * SEC)));
    let fill = |l: &mut RecapLedger| {
        for (cam, id) in [("near", 1), ("mid", 2), ("far", 3)] {
            l.give_up(cam, id);
        }
    };
    let survivors = |store: &MotionStore| {
        let mut l = RecapLedger::new();
        fill(&mut l);
        l.retain(|c, e| store.recap_candidate(c, e, NOW));
        l.gave_up()
            .iter()
            .map(|(c, _)| c.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(survivors(&store), ["mid", "near"]);
    store.set_recap_window_secs(Some(60));
    assert_eq!(survivors(&store), ["near"]);
    store.set_recap_window_secs(Some(3600));
    assert_eq!(survivors(&store), ["far", "mid", "near"]);
}

/// Over many ticks with a window that changes mid-run, the store's answers are those of a fresh store that always had the
/// current window (no drift, no stale state from the earlier window).
#[test]
fn a_window_change_mid_run_matches_a_store_that_always_had_it() {
    let user = window_ms(60);
    let events: Vec<EventDto> = (0..40_u64)
        .map(|i| {
            let cam = format!("c{}", i % 7);
            let end = NOW - i64::try_from(i).unwrap() * 97 * SEC;
            closed(i + 1, &cam, end - 5 * SEC, end)
        })
        .collect();
    let mut live = MotionStore::new();
    live.apply_listing(&events, true);
    let windows = [
        None,
        Some(120_u32),
        Some(3600),
        Some(60),
        Some(0),
        Some(1800),
    ];
    for (step, w) in windows.iter().enumerate() {
        live.set_recap_window_secs(*w);
        let mut fresh = MotionStore::new();
        fresh.set_recap_window_secs(*w);
        fresh.apply_listing(&events, true);
        assert_eq!(live, fresh, "step {step}");
        for tick in 0..120_i64 {
            let now = NOW + tick * 30 * SEC;
            let lists = live.lists(now, user);
            let got = live.recap_holders(&lists, &BTreeSet::new(), now, user);
            let want = fresh.recap_holders(&fresh.lists(now, user), &BTreeSet::new(), now, user);
            assert_eq!(got, want, "step {step} tick {tick}");
            assert!(got.len() <= MAX_RECAP_TILES);
        }
    }
}

// ---- #617 ---------------------------------------------------------------------------------------------------------------

/// #617 with a server window: four cameras are listed first (their newest event, a `restart`, ended 5 s ago, so they are
/// amber and newest) but their latest *eligible* event ended 130 s ago, past a 120 s server window. They hold no slot; the
/// four slots go to the cameras listed after them whose eligible event the server window still covers. With the fallback
/// (600 s) the first four hold instead.
#[test]
fn slots_skip_tiles_listed_first_whose_eligible_event_is_past_the_server_window() {
    let user = window_ms(120);
    let mut store = MotionStore::new();
    store.set_recap_window_secs(Some(120));
    let mut id = 0_u64;
    let mut next = || {
        id += 1;
        id
    };
    for (i, cam) in ["a", "b", "c", "d"].iter().enumerate() {
        let off = i64::try_from(i).unwrap() * SEC;
        let old = NOW - 130 * SEC - off;
        assert!(store.apply(&closed(next(), cam, old - SEC, old)));
        let mut restart = closed(next(), cam, NOW - 6 * SEC - off, NOW - 5 * SEC - off);
        restart.end_reason = Some("restart".to_owned());
        assert!(store.apply(&restart));
    }
    for (i, cam) in ["e", "f", "g", "h", "i"].iter().enumerate() {
        let end = NOW - 20 * SEC - i64::try_from(i).unwrap() * SEC;
        assert!(store.apply(&closed(next(), cam, end - SEC, end)));
    }
    let lists = store.lists(NOW, user);
    assert_eq!(
        lists.recent[..4],
        ["a", "b", "c", "d"],
        "the restart cameras are listed first"
    );
    assert_eq!(lists.recent.len(), 9);
    let holders = store.recap_holders(&lists, &BTreeSet::new(), NOW, user);
    assert_eq!(
        holders.keys().map(String::as_str).collect::<Vec<_>>(),
        ["e", "f", "g", "h"]
    );
    for cam in ["a", "b", "c", "d"] {
        assert_eq!(
            store.recap_key(cam, &lists, &BTreeSet::new(), NOW, user),
            None
        );
    }
    store.set_recap_window_secs(None);
    let lists = store.lists(NOW, user);
    let holders = store.recap_holders(&lists, &BTreeSet::new(), NOW, user);
    assert_eq!(
        holders.keys().map(String::as_str).collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
}

/// A 1 s server window (the smallest the page accepts): only the event that ended under a second ago holds a slot; the
/// other amber tiles hold none rather than wasting one.
#[test]
fn a_one_second_server_window_holds_only_what_it_covers() {
    let user = window_ms(10);
    let mut store = MotionStore::new();
    store.set_recap_window_secs(Some(1));
    assert!(store.apply(&closed(1, "a", NOW - 5 * SEC, NOW - 500)));
    assert!(store.apply(&closed(2, "b", NOW - 5 * SEC, NOW - SEC)));
    assert!(store.apply(&closed(3, "c", NOW - 5 * SEC, NOW - 2 * SEC)));
    let holders = store.recap_holders(&store.lists(NOW, user), &BTreeSet::new(), NOW, user);
    assert_eq!(
        holders.keys().map(String::as_str).collect::<Vec<_>>(),
        ["a"]
    );
}
