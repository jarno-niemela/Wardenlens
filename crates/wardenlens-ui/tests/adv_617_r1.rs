//! Adversary round 1 for #617: the recap ledger's cap and the recap slots, through the public API only. Synthetic values; no
//! network, no clock (fixed instants, TEST-5).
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
use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::motion::{
    Ask, Failure, LIST_LIMIT, LIST_MAX_PAGES, ListingRead, MAX_LEDGER_ENTRIES, MAX_RECAP_TILES,
    MotionStore, NextPage, RecapLedger,
};

const NOW: i64 = 1_768_478_400_000;
const MIN: i64 = 60_000;
const WINDOW: i64 = 10 * MIN;

fn closed(id: u64, camera: &str, ended: i64, reason: &str) -> EventDto {
    EventDto {
        id,
        camera: camera.to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: ended - 30_000,
        ended_at: Some(ended),
        end_reason: Some(reason.to_owned()),
        truncated: false,
        verdict: None,
        filter_reason: None,
    }
}

// ---- the ledger's cap -------------------------------------------------------------------------------------------------

/// The give-up just recorded is the one decision the page needs next (the tile asks the ledger at once). The cap evicts the
/// lowest event id, and an event's id is fixed when it *opens*, so a long event that has just closed can have a lower id than
/// every entry held. Its give-up must not be evicted by its own insertion, or the tile asks again for a recap that was
/// refused for good.
#[test]
fn a_give_up_is_not_evicted_by_its_own_insertion() {
    let mut l = RecapLedger::new();
    for n in 0..u64::try_from(MAX_LEDGER_ENTRIES).unwrap() {
        l.give_up("other", 1_000 + n);
    }
    assert_eq!(l.len(), MAX_LEDGER_ENTRIES);
    l.give_up("long", 5);
    assert!(l.len() <= MAX_LEDGER_ENTRIES);
    assert_eq!(
        l.ask("long", 5, 0),
        Ask::Never,
        "the fresh give-up was evicted at once"
    );
}

/// The same for a failure: the cooldown it starts must survive its own insertion, or the tile asks again at once and the
/// failure count restarts at one (the retry budget the ledger exists to keep).
#[test]
fn a_failure_is_not_evicted_by_its_own_insertion() {
    let mut l = RecapLedger::new();
    for n in 0..u64::try_from(MAX_LEDGER_ENTRIES).unwrap() {
        l.give_up("other", 1_000 + n);
    }
    assert_eq!(l.fail("long", 5, true, 0), Failure::Retry(30_000));
    assert!(l.len() <= MAX_LEDGER_ENTRIES);
    assert_eq!(
        l.failures("long", 5),
        1,
        "the fresh failure was evicted at once"
    );
}

proptest! {
    /// Whatever the order of failures, give-ups and successes, the ledger never holds more than the cap, and
    #[test]
    fn the_ledger_never_exceeds_its_cap(ops in prop::collection::vec((0_u8..3, 0_u64..2_000, any::<bool>()), 0..3_000)) {
        let mut l = RecapLedger::new();
        for (op, id, retry) in ops {
            let cam = if id % 2 == 0 { "a" } else { "b" };
            match op {
                0 => { let _ = l.fail(cam, id, retry, id); }
                1 => l.give_up(cam, id),
                _ => l.succeeded(cam, id),
            }
            prop_assert!(l.len() <= MAX_LEDGER_ENTRIES);
        }
    }
}

// ---- the paged listing ------------------------------------------------------------------------------------------------

/// A server whose every page is empty but carries a cursor (or repeats the same cursor): the read stops at the bound.
#[test]
fn empty_pages_with_a_cursor_stop_at_the_bound() {
    let mut read = ListingRead::new();
    let mut requests = 0_u32;
    loop {
        requests += 1;
        assert!(requests <= LIST_MAX_PAGES, "more requests than the bound");
        match read.take(EventList {
            events: Vec::new(),
            next_cursor: Some("same".to_owned()),
        }) {
            NextPage::Read(c) => assert_eq!(c, "same"),
            NextPage::Capped => break,
            NextPage::Done => panic!("not done: the server had a cursor"),
        }
    }
    assert_eq!(requests, LIST_MAX_PAGES);
    assert!(read.capped());
    assert_eq!(read.into_events().len(), 0);
}

/// Every page over the limit: the events held never exceed `LIST_MAX_PAGES * LIST_LIMIT`, pages after the room is used add
/// nothing.
#[test]
fn oversized_pages_are_bounded_over_the_whole_read() {
    let bound = usize::try_from(LIST_MAX_PAGES * LIST_LIMIT).unwrap();
    let mut read = ListingRead::new();
    let mut n = 0_u64;
    for _ in 0..LIST_MAX_PAGES {
        let events = (0..700)
            .map(|_| {
                n += 1;
                closed(n, "a", NOW - MIN, "stopped")
            })
            .collect();
        let _ = read.take(EventList {
            events,
            next_cursor: Some("c".to_owned()),
        });
    }
    assert_eq!(read.into_events().len(), bound);
}

/// A duplicated event across two pages (the server listed it twice as it moved) is held once.
#[test]
fn an_event_repeated_across_pages_is_held_once() {
    let mut read = ListingRead::new();
    let e = closed(7, "a", NOW - MIN, "stopped");
    let _ = read.take(EventList {
        events: vec![e.clone()],
        next_cursor: Some("c".to_owned()),
    });
    let _ = read.take(EventList {
        events: vec![e],
        next_cursor: None,
    });
    let mut s = MotionStore::new();
    s.apply_listing(&read.into_events(), false);
    assert_eq!(s.event_count("a"), 1);
}

// ---- the recap slots --------------------------------------------------------------------------------------------------

/// A given-up event of one camera does not hide an event with the same id of another camera, and the slot it frees goes to the
/// next camera that can hold a recap, in the order of the recent list.
#[test]
fn a_given_up_camera_frees_its_slot_for_the_next_one_only() {
    let mut s = MotionStore::new();
    let names = ["a", "b", "c", "d", "e", "f"];
    for (n, c) in names.iter().enumerate() {
        // Same event id for every camera: the ledger is keyed by camera and event.
        s.apply(&closed(
            42,
            c,
            NOW - MIN - i64::try_from(n).unwrap() * 1_000,
            "stopped",
        ));
    }
    let grid: BTreeSet<String> = names.iter().map(|c| (*c).to_owned()).collect();
    let lists = s.lists_on(NOW, WINDOW, &grid);
    let gave_up: BTreeSet<(String, u64)> = std::iter::once(("b".to_owned(), 42)).collect();
    let holders: Vec<&str> = names
        .iter()
        .copied()
        .filter(|c| s.recap_key(c, &lists, &gave_up, NOW, WINDOW).is_some())
        .collect();
    assert_eq!(holders.len(), MAX_RECAP_TILES);
    assert_eq!(holders, ["a", "c", "d", "e"]);
}
