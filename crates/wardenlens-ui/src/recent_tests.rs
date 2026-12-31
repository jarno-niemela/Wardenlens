//! Tests of the pure Recent-page module (task #325). Host only.

use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::api::ops::LIST_EVENTS;
#[cfg(not(target_arch = "wasm32"))]
use crate::api::spec;
use crate::api::types::{EventDto, EventList};

/// 2026-01-15T12:00:00Z, the e2e world's start.
const NOON: i64 = 1_768_478_400_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn ev(id: u64, camera: &str, kind: &str, start: i64, end: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: camera.to_owned(),
        kind: kind.to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: start,
        ended_at: end,
        end_reason: end.map(|_| "stopped".to_owned()),
        truncated: false,
        verdict: None,
        filter_reason: None,
    }
}

fn ids(feed: &Feed) -> Vec<u64> {
    feed.cards().iter().map(|e| e.id).collect()
}

fn page(events: Vec<EventDto>, next: Option<&str>) -> EventList {
    EventList {
        events,
        next_cursor: next.map(str::to_owned),
    }
}

fn pairs(q: &Query, cursor: Option<&str>) -> Vec<(String, String)> {
    q.pairs(cursor)
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

fn filter(camera: Option<&str>, kind: Option<&str>, range: Range) -> Filter {
    Filter {
        camera: camera.map(str::to_owned),
        kind: kind.map(str::to_owned),
        range,
        show: Show::Shown,
    }
}

// ---- the filter and the query ----

#[test]
fn every_range_value_reads_back_and_a_stranger_does_not() {
    for r in Range::ALL {
        assert_eq!(Range::from_value(r.value()), Some(r), "{r:?}");
        assert_ne!(r.label(), "");
    }
    for bad in ["", "1H", "any ", "30d", "7d\n"] {
        assert_eq!(Range::from_value(bad), None, "{bad:?}");
    }
    let spans: Vec<Option<i64>> = Range::ALL.iter().map(|r| r.span_ms()).collect();
    assert_eq!(spans, [Some(HOUR), Some(DAY), Some(7 * DAY), None]);
}

#[test]
fn the_default_is_every_camera_every_kind_over_the_last_day() {
    let f = Filter::default();
    assert_eq!(
        (f.camera(), f.kind(), f.range()),
        (None, None, Range::Last24h)
    );
}

/// Every kind the page offers, over every range: the request is either refused before it exists, or it carries both bounds
/// no more than seven days apart (the server answers 400 for anything else). TEST-9: the whole input space.
#[test]
fn a_kind_never_goes_out_without_both_bounds_at_most_seven_days_apart() {
    for (wire, _) in KINDS {
        for range in Range::ALL {
            for now in [NOON, NOON + 1, 4_000_000_000_000] {
                let f = filter(None, Some(wire), range);
                match Query::new(&f, now) {
                    None => assert_eq!(range, Range::Any, "{wire} {range:?} {now}"),
                    Some(q) => {
                        let (from, to) = (q.from_ms.expect("from"), q.to_ms.expect("to"));
                        assert!(to - from <= MAX_KIND_SPAN_MS, "{wire} {range:?}");
                        assert!(from <= to);
                        let p = pairs(&q, None);
                        assert!(
                            p.iter().any(|(k, _)| k == "from") && p.iter().any(|(k, _)| k == "to")
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn the_builders_never_make_a_filter_with_a_kind_and_no_range() {
    // Choosing a kind while the range is "any time" narrows the range to the last day instead of refusing the choice.
    let any = Filter::default().with_range(Range::Any);
    assert_eq!(any.range(), Range::Any);
    let with_kind = any.with_kind(Some("person"));
    assert_eq!(with_kind.kind(), Some("person"));
    assert_eq!(with_kind.range(), Range::Last24h);
    // And "any time" is refused while a kind is chosen.
    let still = with_kind.with_range(Range::Any);
    assert_eq!(still.range(), Range::Last24h);
    // Dropping the kind allows it again.
    assert_eq!(
        still.with_kind(None).with_range(Range::Any).range(),
        Range::Any
    );
    // Every combination of the builders ends in a filter whose query exists.
    for range in Range::ALL {
        for kind in [None, Some("motion"), Some("line_cross")] {
            for order in 0..2 {
                let base = Filter::default();
                let f = if order == 0 {
                    base.with_range(range)
                        .with_kind(kind.map(str::to_owned).as_deref())
                } else {
                    base.with_kind(kind).with_range(range)
                };
                assert!(Query::new(&f, NOON).is_some(), "{f:?}");
            }
        }
    }
}

#[test]
fn a_kind_the_page_does_not_offer_is_dropped_and_a_camera_is_kept_as_given() {
    for bad in [
        "",
        "Person",
        "person ",
        "client_disconnect",
        "x&kind=y",
        "../x",
    ] {
        assert_eq!(
            Filter::default().with_kind(Some(bad)).kind(),
            None,
            "{bad:?}"
        );
    }
    for (wire, label) in KINDS {
        assert_eq!(Filter::default().with_kind(Some(wire)).kind(), Some(wire));
        assert_ne!(label, "");
    }
    let f = Filter::default().with_camera(Some("cam-1"));
    assert_eq!(f.camera(), Some("cam-1"));
    assert_eq!(f.with_camera(None).camera(), None);
    // An empty camera is "all cameras".
    assert_eq!(Filter::default().with_camera(Some("")).camera(), None);
}

#[test]
fn a_kind_over_a_forced_any_range_has_no_query() {
    // The fields are private to the module, so only the module's own tests can build the bad state: the guard in `new`
    // is what stops it even then.
    assert!(Query::new(&filter(None, Some("person"), Range::Any), NOON).is_none());
}

#[test]
fn the_bounds_are_the_range_before_now_in_rfc3339_and_a_kindless_any_has_none() {
    let q = Query::new(&filter(Some("cam-1"), None, Range::Last24h), NOON).expect("query");
    assert_eq!(
        pairs(&q, None),
        [
            ("camera", "cam-1"),
            ("from", "2026-01-14T12:00:00.000Z"),
            ("to", "2026-01-15T12:00:00.000Z"),
            ("limit", "50"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    let q = Query::new(&filter(None, Some("person"), Range::Last7d), NOON).expect("query");
    let p = pairs(&q, Some("c1:ab"));
    assert_eq!(
        p,
        [
            ("kind", "person"),
            ("from", "2026-01-08T12:00:00.000Z"),
            ("to", "2026-01-15T12:00:00.000Z"),
            ("limit", "50"),
            ("cursor", "c1:ab"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    let q = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    assert_eq!(pairs(&q, None), [("limit".to_owned(), "50".to_owned())]);
    let q = Query::new(&filter(None, None, Range::LastHour), NOON).expect("query");
    assert_eq!(q.from_ms, Some(NOON - HOUR));
    assert_eq!(q.to_ms, Some(NOON));
}

#[test]
fn a_time_outside_the_range_the_date_text_can_hold_has_no_query() {
    // `rfc3339` refuses a time before 2000 or after 2099; the query is not built rather than sent with a bad date.
    assert!(Query::new(&filter(None, None, Range::LastHour), 0).is_none());
    assert!(Query::new(&filter(None, None, Range::LastHour), i64::MAX).is_none());
    // With no bound at all, the time does not matter.
    assert!(Query::new(&filter(None, None, Range::Any), 0).is_some());
}

/// Every pair the page can send is one `build_url` accepts for the operation: a name the table declares, a value of its
/// type, each at most once. Odd cursor and camera text is encoded, not interpreted. (`api::spec` reads what the page
/// cannot: it exists on the host only.)
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_query_builds_a_url_for_the_operation_table() {
    for cursor in [
        None,
        Some("c50:1f"),
        Some("a+b/c=d%20e&f=g"),
        Some("\u{e9}"),
    ] {
        for camera in [None, Some("cam-1"), Some("a b&c")] {
            for kind in [None, Some("person")] {
                for range in Range::ALL {
                    let f = filter(camera, kind, range);
                    let Some(q) = Query::new(&f, NOON) else {
                        continue;
                    };
                    let owned = q.pairs(cursor);
                    let borrowed: Vec<(&str, &str)> =
                        owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
                    let url = spec::build_url(&LIST_EVENTS, &[], &borrowed).expect("url");
                    assert!(
                        url.starts_with(&format!("{}?", spec::path(&LIST_EVENTS))),
                        "{url}"
                    );
                    assert!(url.contains("limit=50"), "{url}");
                    assert!(!url.contains(' ') && !url.contains("&f=g"), "{url}");
                }
            }
        }
    }
}

#[test]
fn the_limit_is_within_what_the_server_accepts() {
    assert!((1..=1000).contains(&PAGE_LIMIT));
    assert_eq!(
        MAX_CARDS,
        usize::try_from(PAGE_LIMIT).expect("fits") * MAX_PAGES + 100
    );
}

// ---- live matching ----

#[test]
fn a_live_event_is_kept_only_when_it_matches_the_filter() {
    let q = |camera, kind, range| Query::new(&filter(camera, kind, range), NOON).expect("query");
    let open = ev(1, "cam-1", "person", NOON - 5_000, None);
    let table: [(Query, &EventDto, bool); 8] = [
        (q(None, None, Range::Last24h), &open, true),
        (q(Some("cam-1"), None, Range::Last24h), &open, true),
        (q(Some("cam-2"), None, Range::Last24h), &open, false),
        (q(None, Some("person"), Range::Last24h), &open, true),
        (q(None, Some("vehicle"), Range::Last24h), &open, false),
        (
            q(Some("cam-1"), Some("person"), Range::LastHour),
            &open,
            true,
        ),
        (
            q(Some("cam-2"), Some("person"), Range::LastHour),
            &open,
            false,
        ),
        (
            q(Some("cam-1"), Some("vehicle"), Range::LastHour),
            &open,
            false,
        ),
    ];
    for (query, event, want) in table {
        assert_eq!(query.matches_live(event), want, "{query:?}");
    }
}

#[test]
fn a_live_event_must_not_end_before_the_range_begins_and_an_open_one_never_does() {
    let q = Query::new(&filter(None, None, Range::LastHour), NOON).expect("query");
    let from = NOON - HOUR;
    assert!(
        q.matches_live(&ev(1, "c", "motion", from - DAY, None)),
        "open: no end"
    );
    assert!(
        q.matches_live(&ev(2, "c", "motion", from - 10, Some(from))),
        "ends at from"
    );
    assert!(
        !q.matches_live(&ev(3, "c", "motion", from - 10, Some(from - 1))),
        "ended before from"
    );
    // No upper bound is applied: an event the server dates a little after the browser's clock still shows.
    assert!(q.matches_live(&ev(4, "c", "motion", NOON + 60_000, None)));
    // Any time has no bound at all.
    let any = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    assert!(any.matches_live(&ev(5, "c", "motion", 0, Some(1))));
}

// ---- the requery after a resync ----

#[test]
fn the_requery_starts_an_hour_before_the_newest_card_and_stays_inside_the_filter() {
    let day = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let later = NOON + 10 * 60_000;
    // From the newest card less the longest event; no `to`, so everything newer is included.
    let r = day
        .requery_from(Some(NOON - 5 * 60_000), later)
        .expect("requery");
    assert_eq!(r.from_ms, Some(NOON - 5 * 60_000 - MAX_EVENT_DURATION_MS));
    assert_eq!(r.to_ms, None);
    // Never before the filter's own start.
    let r = day
        .requery_from(Some(NOON - 2 * DAY), later)
        .expect("requery");
    assert_eq!(r.from_ms, day.from_ms);
    // Camera and kind carry over; a kind gets both bounds, the span at most seven days.
    let kind =
        Query::new(&filter(Some("cam-1"), Some("person"), Range::Last7d), NOON).expect("query");
    let r = kind
        .requery_from(Some(NOON - 5 * 60_000), later)
        .expect("requery");
    assert_eq!(
        (r.camera.as_deref(), r.kind.as_deref()),
        (Some("cam-1"), Some("person"))
    );
    assert_eq!(r.to_ms, Some(later + KIND_REQUERY_SLACK_MS));
    assert!(r.to_ms.expect("to") - r.from_ms.expect("from") <= MAX_KIND_SPAN_MS);
    // A page left open for days: the clamp keeps the span legal for a kind.
    let much_later = NOON + 30 * DAY;
    let r = kind
        .requery_from(Some(NOON - 5 * 60_000), much_later)
        .expect("requery");
    assert_eq!(
        r.from_ms,
        Some(much_later + KIND_REQUERY_SLACK_MS - MAX_KIND_SPAN_MS)
    );
    assert_eq!(r.to_ms, Some(much_later + KIND_REQUERY_SLACK_MS));
    // A newest card dated after the clock: from never passes to.
    let r = kind
        .requery_from(Some(much_later + DAY), much_later)
        .expect("requery");
    assert!(r.from_ms <= r.to_ms);
    // Any time with no kind: from only.
    let any = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    let r = any
        .requery_from(Some(NOON - 5 * 60_000), later)
        .expect("requery");
    assert_eq!((r.from_ms, r.to_ms), (Some(NOON - 5 * 60_000 - HOUR), None));
}

// ---- the feed ----

#[test]
fn a_page_is_shown_newest_first_with_ties_broken_by_id_and_no_id_twice() {
    let mut feed = Feed::default();
    feed.replace(page(
        vec![
            ev(3, "c", "motion", 100, Some(110)),
            ev(5, "c", "motion", 200, Some(210)),
            ev(4, "c", "motion", 200, Some(210)),
            ev(3, "c", "motion", 100, Some(110)),
        ],
        Some("n1"),
    ));
    assert_eq!(ids(&feed), [5, 4, 3]);
    assert!(feed.can_load_more());
    assert_eq!(feed.next(), Some("n1"));
}

#[test]
fn the_next_page_is_appended_without_a_repeat_and_the_last_page_ends_the_list() {
    let mut feed = Feed::default();
    feed.replace(page(
        vec![
            ev(9, "c", "motion", 900, Some(901)),
            ev(8, "c", "motion", 800, Some(801)),
        ],
        Some("n1"),
    ));
    // An event of the first page comes again (it moved while paging): shown once.
    feed.append(page(
        vec![
            ev(8, "c", "motion", 800, Some(801)),
            ev(7, "c", "motion", 700, Some(701)),
        ],
        None,
    ));
    assert_eq!(ids(&feed), [9, 8, 7]);
    assert!(!feed.can_load_more());
    assert_eq!(feed.next(), None);
}

#[test]
fn at_most_the_page_cap_of_pages_is_loaded_and_the_list_says_it_was_cut() {
    let mut feed = Feed::default();
    let mut id = 10_000_u64;
    let mut make = |n: i64| {
        (0..n)
            .map(|_| {
                id -= 1;
                ev(
                    id,
                    "c",
                    "motion",
                    i64::try_from(id).expect("small"),
                    Some(i64::try_from(id).expect("small")),
                )
            })
            .collect::<Vec<_>>()
    };
    feed.replace(page(make(50), Some("n")));
    assert_eq!(feed.pages(), 1);
    for expected in 2..=MAX_PAGES {
        assert!(feed.can_load_more(), "page {expected}");
        feed.append(page(make(50), Some("n")));
        assert_eq!(feed.pages(), expected);
    }
    // The cap is reached although the server has more: nothing more is asked for, and the list says why.
    assert_eq!(feed.cards().len(), 50 * MAX_PAGES);
    assert!(!feed.can_load_more());
    assert!(feed.is_cut());
    // A fresh first page starts the count again.
    feed.replace(page(make(3), None));
    assert_eq!(
        (feed.pages(), feed.cards().len(), feed.is_cut()),
        (1, 3, false)
    );
}

#[test]
fn live_inserts_cannot_grow_the_list_past_the_card_cap() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.replace(page(
        vec![ev(1, "c", "motion", NOON - 100_000, Some(NOON - 99_000))],
        None,
    ));
    for i in 0..u64::try_from(MAX_CARDS + 50).expect("small") {
        let start = NOON + i64::try_from(i).expect("small");
        assert!(feed.apply_live(&q, ev(100 + i, "c", "motion", start, None)));
    }
    assert_eq!(feed.cards().len(), MAX_CARDS);
    // The oldest are the ones dropped, and the list says so; the original old card is gone.
    assert!(feed.is_cut());
    assert!(!ids(&feed).contains(&1));
    assert_eq!(
        feed.cards().first().map(|e| e.id),
        Some(100 + u64::try_from(MAX_CARDS + 49).expect("small"))
    );
    assert!(!feed.can_load_more());
}

#[test]
fn a_live_event_goes_to_the_top_updates_in_place_and_a_closed_one_is_never_reopened() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.replace(page(
        vec![ev(2, "c", "motion", NOON - 10_000, Some(NOON - 5_000))],
        None,
    ));
    // Opened: a card at the top.
    assert!(feed.apply_live(&q, ev(3, "c", "person", NOON, None)));
    assert_eq!(ids(&feed), [3, 2]);
    assert_eq!(feed.cards().first().and_then(|e| e.ended_at), None);
    // Closed: the same card, now ended; not a second one.
    assert!(feed.apply_live(&q, ev(3, "c", "person", NOON, Some(NOON + 9_000))));
    assert_eq!(ids(&feed), [3, 2]);
    assert_eq!(
        feed.cards().first().and_then(|e| e.ended_at),
        Some(NOON + 9_000)
    );
    // A late, older "open" copy (a REST page that raced the close) does not reopen it.
    assert!(!feed.apply_live(&q, ev(3, "c", "person", NOON, None)));
    assert_eq!(
        feed.cards().first().and_then(|e| e.ended_at),
        Some(NOON + 9_000)
    );
    // The same event again changes nothing.
    assert!(!feed.apply_live(&q, ev(3, "c", "person", NOON, Some(NOON + 9_000))));
}

#[test]
fn a_live_event_that_does_not_match_the_filter_is_not_inserted() {
    let q =
        Query::new(&filter(Some("cam-1"), Some("person"), Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    for (id, camera, kind) in [
        (1, "cam-2", "person"),
        (2, "cam-1", "vehicle"),
        (3, "cam-2", "vehicle"),
    ] {
        assert!(!feed.apply_live(&q, ev(id, camera, kind, NOON, None)));
    }
    assert_eq!(feed.cards(), []);
    assert!(feed.apply_live(&q, ev(4, "cam-1", "person", NOON, None)));
    assert_eq!(ids(&feed), [4]);
}

#[test]
fn a_live_event_older_than_the_oldest_card_waits_for_its_page_unless_there_is_none_left() {
    let q = Query::new(&filter(None, None, Range::Last7d), NOON).expect("query");
    let mut feed = Feed::default();
    feed.replace(page(
        vec![ev(9, "c", "motion", NOON - 1_000, Some(NOON - 900))],
        Some("more"),
    ));
    // It would sit past the end of what is loaded, with pages still to come: those pages bring it.
    assert!(!feed.apply_live(&q, ev(1, "c", "motion", NOON - DAY, Some(NOON - DAY + 5))));
    assert_eq!(ids(&feed), [9]);
    // On the last page it is shown.
    feed.replace(page(
        vec![ev(9, "c", "motion", NOON - 1_000, Some(NOON - 900))],
        None,
    ));
    assert!(feed.apply_live(&q, ev(1, "c", "motion", NOON - DAY, Some(NOON - DAY + 5))));
    assert_eq!(ids(&feed), [9, 1]);
}

#[test]
fn a_merge_keeps_what_the_list_has_and_adds_the_rest_sorted() {
    let mut feed = Feed::default();
    feed.replace(page(
        vec![
            ev(5, "c", "motion", 500, None),
            ev(3, "c", "motion", 300, Some(310)),
        ],
        Some("n"),
    ));
    // The requery brings 5 closed, 4 new in the middle, and 3 again.
    feed.merge(vec![
        ev(5, "c", "motion", 500, Some(520)),
        ev(4, "c", "motion", 400, Some(410)),
        ev(3, "c", "motion", 300, Some(310)),
    ]);
    assert_eq!(ids(&feed), [5, 4, 3]);
    assert_eq!(feed.cards().first().and_then(|e| e.ended_at), Some(520));
    // The page counter and the cursor are not touched by a merge.
    assert_eq!((feed.pages(), feed.next()), (1, Some("n")));
}

#[test]
fn a_snapshot_adds_the_open_events_and_asks_for_a_requery_when_a_held_open_event_is_gone() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.mark_synced();
    feed.replace(page(
        vec![
            ev(7, "c", "motion", NOON - 1_000, None),
            ev(6, "c", "motion", NOON - 2_000, Some(NOON - 1_500)),
        ],
        None,
    ));
    // The snapshot holds 7 still open and 8 new: no held open event is missing.
    let stale = feed.apply_snapshot(
        &q,
        vec![
            ev(7, "c", "motion", NOON - 1_000, None),
            ev(8, "c", "motion", NOON, None),
        ],
        false,
    );
    assert!(!stale);
    assert_eq!(ids(&feed), [8, 7, 6]);
    // The snapshot omits 7 and 8: both closed while the socket was away. Their closing is not known here.
    let stale = feed.apply_snapshot(&q, vec![], false);
    assert!(stale);
    // Closed cards (6) never count as missing.
    let mut closed_only = Feed::default();
    closed_only.mark_synced();
    closed_only.replace(page(vec![ev(6, "c", "motion", 1, Some(2))], None));
    assert!(!closed_only.apply_snapshot(&q, vec![], false));
    // A snapshot event that does not match the filter is not added.
    let narrow = Query::new(&filter(Some("cam-9"), None, Range::Last24h), NOON).expect("query");
    let mut empty = Feed::default();
    empty.mark_synced();
    empty.first_page(page(vec![], None));
    assert!(!empty.apply_snapshot(&narrow, vec![ev(1, "c", "motion", NOON, None)], false));
    assert_eq!(empty.cards(), []);
}

#[test]
fn the_newest_card_is_the_one_the_requery_counts_from() {
    let mut feed = Feed::default();
    assert_eq!(feed.newest_started(), None);
    feed.replace(page(
        vec![
            ev(2, "c", "motion", 700, Some(701)),
            ev(1, "c", "motion", 100, Some(101)),
        ],
        None,
    ));
    assert_eq!(feed.newest_started(), Some(700));
    feed.clear();
    assert_eq!(
        (feed.cards().len(), feed.pages(), feed.next()),
        (0, 0, None)
    );
}

// ---- text and links ----

#[test]
fn a_card_links_to_the_clip_two_seconds_before_the_start() {
    let e = ev(1, "cam-1", "person", NOON, None);
    assert_eq!(CLIP_LEAD_MS, 2_000);
    assert_eq!(
        card_href(&e),
        Some(format!("/live/cam-1?t={}", NOON - 2_000))
    );
    // It reads back as the time the playback route understands.
    let href = card_href(&e).expect("href");
    let (_, query) = href.split_once('?').expect("query");
    assert_eq!(crate::routes::playback_time(query), Some(NOON - 2_000));
    // An id that is not a path segment, or a time the route refuses, is not a link.
    for bad in ["", "a/b", "..", "a b", "a?b", "x#y"] {
        assert_eq!(
            card_href(&ev(2, bad, "motion", NOON, None)),
            None,
            "{bad:?}"
        );
    }
    assert_eq!(
        card_href(&ev(
            3,
            "cam-1",
            "motion",
            crate::timeline::MIN_WALL_MS + 1_999,
            None
        )),
        None
    );
    assert!(
        card_href(&ev(
            3,
            "cam-1",
            "motion",
            crate::timeline::MIN_WALL_MS + 2_000,
            None
        ))
        .is_some()
    );
}

#[test]
fn the_duration_says_ongoing_for_an_open_event_and_otherwise_the_two_largest_units() {
    let d = |end: Option<i64>| duration_text(&ev(1, "c", "motion", NOON, end));
    assert_eq!(d(None), "ongoing");
    let table: [(i64, &str); 9] = [
        (0, "0 s"),
        (999, "0 s"),
        (1_000, "1 s"),
        (59_999, "59 s"),
        (60_000, "1 min"),
        (65_000, "1 min 5 s"),
        (3_599_000, "59 min 59 s"),
        (3_600_000, "1 h"),
        (3_725_000, "1 h 2 min"),
    ];
    for (ms, want) in table {
        assert_eq!(d(Some(NOON + ms)), want, "{ms}");
    }
    // An end before the start (clock skew) is zero, not a negative or a panic.
    assert_eq!(d(Some(NOON - 5_000)), "0 s");
    assert_eq!(
        duration_text(&ev(1, "c", "motion", i64::MIN, Some(i64::MAX))),
        "2562047788015 h 12 min"
    );
}

#[test]
fn the_start_is_a_utc_date_and_time_and_a_time_out_of_range_says_so() {
    assert_eq!(start_text(NOON), "2026-01-15 12:00:00 UTC");
    assert_eq!(start_text(NOON + 59_999), "2026-01-15 12:00:59 UTC");
    assert_eq!(start_text(0), "unknown time");
    assert_eq!(start_text(i64::MAX), "unknown time");
}

#[test]
fn a_kind_shows_its_label_and_an_unknown_kind_shows_as_the_text_it_is() {
    for (wire, label) in KINDS {
        assert_eq!(kind_label(wire), label);
    }
    assert_eq!(kind_label("line_cross"), "Line crossing");
    assert_eq!(
        kind_label("<img src=x onerror=alert(1)>"),
        "<img src=x onerror=alert(1)>"
    );
    assert_eq!(KINDS.len(), 8);
}

#[test]
fn the_ready_flag_needs_the_first_page_and_the_camera_names() {
    for events in [Load::Loading, Load::Ready, Load::Failed] {
        for cameras in [false, true] {
            assert_eq!(
                recent_data_ready(events, cameras),
                events != Load::Loading && cameras
            );
        }
    }
}

#[test]
fn the_first_page_joins_live_arrivals_instead_of_wiping_them() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    // The socket was quicker than the request.
    assert!(feed.apply_live(&q, ev(9, "c", "motion", NOON, None)));
    feed.first_page(page(
        vec![ev(8, "c", "motion", NOON - 5_000, Some(NOON - 4_000))],
        Some("n"),
    ));
    assert_eq!(ids(&feed), [9, 8]);
    assert_eq!((feed.pages(), feed.next()), (1, Some("n")));
    // `replace` is the one that starts from nothing.
    feed.replace(page(vec![ev(1, "c", "motion", 1, Some(2))], None));
    assert_eq!(ids(&feed), [1]);
}

#[test]
fn the_notice_follows_the_load_and_hides_once_a_card_is_shown() {
    let table = [
        (Load::Loading, 0, Notice::Loading, "loading"),
        (Load::Failed, 0, Notice::Failed, "error"),
        (Load::Ready, 0, Notice::Empty, "empty"),
        (Load::Loading, 1, Notice::None, "none"),
        (Load::Failed, 3, Notice::None, "none"),
        (Load::Ready, 7, Notice::None, "none"),
    ];
    for (load, cards, want, attribute) in table {
        let got = Notice::of(load, cards);
        assert_eq!(got, want, "{load:?} {cards}");
        assert_eq!(got.attribute(), attribute);
        assert_eq!(got.text().is_empty(), got == Notice::None);
    }
}

#[test]
fn the_page_cap_cuts_only_when_the_server_has_more() {
    let mut feed = Feed::default();
    feed.replace(page(vec![ev(1, "c", "motion", 1, Some(2))], Some("n")));
    for _ in 1..MAX_PAGES - 1 {
        feed.append(page(vec![], Some("n")));
    }
    assert_eq!(feed.pages(), MAX_PAGES - 1);
    assert!(
        !feed.is_cut() && feed.can_load_more(),
        "one page short of the cap"
    );
    // The last page the cap allows: with more behind it, the list is cut; with nothing behind it, it is simply complete.
    let mut with_more = feed.clone();
    with_more.append(page(vec![], Some("n")));
    assert_eq!(with_more.pages(), MAX_PAGES);
    assert!(with_more.is_cut() && !with_more.can_load_more());
    feed.append(page(vec![], None));
    assert_eq!(feed.pages(), MAX_PAGES);
    assert!(!feed.is_cut() && !feed.can_load_more());
}

#[test]
fn the_server_span_limit_is_exact_and_the_card_cap_holds_exactly_that_many() {
    let kind_query = |span: i64| Query {
        camera: None,
        kind: Some("person".to_owned()),
        from_ms: Some(NOON - span),
        to_ms: Some(NOON),
        show: Show::Shown,
    };
    assert!(
        kind_query(MAX_KIND_SPAN_MS).checked().is_some(),
        "exactly seven days"
    );
    assert!(
        kind_query(MAX_KIND_SPAN_MS + 1).checked().is_none(),
        "one millisecond more"
    );
    assert!(kind_query(0).checked().is_some());
    // The card cap: exactly the cap is kept whole, one more cuts the oldest.
    let events = |n: usize| -> Vec<EventDto> {
        (0..n)
            .map(|i| {
                ev(
                    u64::try_from(i + 1).expect("small"),
                    "c",
                    "motion",
                    i64::try_from(i).expect("small"),
                    Some(1_000_000),
                )
            })
            .collect()
    };
    let mut feed = Feed::default();
    feed.merge(events(MAX_CARDS));
    assert_eq!((feed.cards().len(), feed.is_cut()), (MAX_CARDS, false));
    let mut over = Feed::default();
    over.merge(events(MAX_CARDS + 1));
    assert_eq!((over.cards().len(), over.is_cut()), (MAX_CARDS, true));
    assert!(!ids(&over).contains(&1), "the oldest went");
}

#[test]
fn only_the_cursor_the_list_waits_for_is_the_next_one() {
    let mut feed = Feed::default();
    assert!(!feed.is_next_cursor("a"), "no cursor yet");
    feed.replace(page(vec![], Some("a")));
    assert!(feed.is_next_cursor("a"));
    assert!(!feed.is_next_cursor("b") && !feed.is_next_cursor(""));
    // After the page for "a" is taken, a second answer for "a" is a repeat.
    feed.append(page(vec![], Some("b")));
    assert!(!feed.is_next_cursor("a") && feed.is_next_cursor("b"));
    feed.append(page(vec![], None));
    assert!(!feed.is_next_cursor("b"), "the last page ended the list");
}

// ---- a close is never lost, and an unconfirmed open card is found ----

/// A list with a next page whose oldest card is `NOON - 10 * MIN`, and the query that matches everything.
fn paged_feed() -> (Feed, Query) {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(page(
        vec![ev(2, "cam-1", "motion", NOON - 10 * 60_000, Some(NOON))],
        Some("c1"),
    ));
    (feed, q)
}

fn judged(mut event: EventDto, verdict: &str, reason: Option<&str>) -> EventDto {
    event.verdict = Some(verdict.to_owned());
    event.filter_reason = reason.map(str::to_owned);
    event
}

/// The answer to "Not a false alarm" (#841): the card stays in its place and is real, whichever copy comes later.
#[test]
fn a_correction_changes_the_card_in_its_place_and_no_older_copy_undoes_it() {
    let query = Query::new(&Filter::default().with_show(Show::All), NOON).unwrap();
    let mut feed = Feed::default();
    feed.restart(Show::All);
    let filtered = judged(older_closed(1), "filtered", Some("streak"));
    let real = judged(older_closed(1), "real", None);
    let newer = ev(2, "cam-1", "motion", NOON - 60_000, Some(NOON - 50_000));
    feed.first_page(EventList {
        events: vec![newer.clone(), filtered.clone()],
        next_cursor: None,
    });
    assert!(feed.corrected(real.clone()));
    assert_eq!(feed.cards(), [newer.clone(), real.clone()]);
    assert!(!feed.corrected(real.clone()), "the socket told it already");
    feed.apply_live(&query, filtered.clone());
    feed.merge(vec![filtered.clone()]);
    assert_eq!(feed.cards(), [newer, real]);

    // It is no card (any more): it does not become one, and a page read before brings it back as real.
    let mut feed = Feed::default();
    feed.restart(Show::All);
    let real = judged(older_closed(3), "real", None);
    assert!(!feed.corrected(real.clone()));
    assert_eq!(feed.cards(), []);
    feed.first_page(EventList {
        events: vec![judged(older_closed(3), "filtered", Some("streak"))],
        next_cursor: None,
    });
    assert_eq!(feed.cards(), [real]);
}

/// A row can be behind the event: the answer does not open a card again that the socket has closed.
#[test]
fn a_correction_does_not_open_a_closed_card() {
    let mut feed = Feed::default();
    feed.restart(Show::All);
    feed.first_page(EventList {
        events: vec![judged(older_closed(1), "filtered", Some("streak"))],
        next_cursor: None,
    });
    feed.corrected(judged(older_open(1), "real", None));
    assert_eq!(feed.cards(), [judged(older_closed(1), "real", None)]);
}

fn older_closed(id: u64) -> EventDto {
    ev(
        id,
        "cam-1",
        "motion",
        NOON - 20 * 60_000,
        Some(NOON - 19 * 60_000),
    )
}

fn older_open(id: u64) -> EventDto {
    ev(id, "cam-1", "motion", NOON - 20 * 60_000, None)
}

#[test]
fn a_close_for_an_unlisted_event_is_applied_when_any_kind_of_page_brings_it_open() {
    // Each way a page reaches the list: the next page, a first page, a requery's merge.
    type Bring = fn(&mut Feed, EventList);
    let ways: [(&str, Bring); 3] = [
        ("append", |f, l| f.append(l)),
        ("first_page", |f, l| f.first_page(l)),
        ("merge", |f, l| {
            f.merge(l.events);
        }),
    ];
    for (label, bring) in ways {
        let (mut feed, q) = paged_feed();
        assert!(!feed.apply_live(&q, older_closed(1)), "{label}: not shown");
        assert!(ids(&feed) == vec![2], "{label}");
        bring(&mut feed, page(vec![older_open(1)], None));
        let card = feed.cards().iter().find(|c| c.id == 1).expect("listed");
        assert!(
            card.ended_at.is_some(),
            "{label}: the card still says ongoing"
        );
        // Applied once, then forgotten: a later open copy is not closed by a ghost.
        let mut again = feed.clone();
        again.clear();
        again.merge(vec![older_open(1)]);
        assert!(again.cards()[0].ended_at.is_none(), "{label}: held twice");
    }
}

#[test]
fn an_open_event_older_than_the_oldest_card_is_not_remembered() {
    let (mut feed, q) = paged_feed();
    assert!(!feed.apply_live(&q, older_open(1)));
    feed.append(page(vec![older_closed(1)], None));
    // The page's closed copy stands; nothing was held that could change it.
    assert_eq!(feed.cards()[1].ended_at, Some(NOON - 19 * 60_000));
}

#[test]
fn a_held_close_never_changes_a_closed_card_and_the_latest_close_per_id_is_kept() {
    let (mut feed, q) = paged_feed();
    let mut first = older_closed(1);
    first.ended_at = Some(NOON - 18 * 60_000);
    feed.apply_live(&q, first);
    let second = older_closed(1);
    feed.apply_live(&q, second.clone());
    feed.append(page(vec![older_open(1)], None));
    assert_eq!(feed.cards()[1], second, "one held copy per id, the newest");
    // A closed card is left as the page has it.
    let (mut feed, q) = paged_feed();
    feed.apply_live(&q, older_closed(1));
    let mut page_copy = older_closed(1);
    page_copy.end_reason = Some("tamper".to_owned());
    feed.append(page(vec![page_copy.clone()], None));
    assert_eq!(feed.cards()[1], page_copy);
}

#[test]
fn the_remembered_closes_are_bounded_and_survive_a_clear() {
    let (mut feed, q) = paged_feed();
    let total = u64::try_from(MAX_HELD).expect("cap") + 1;
    for id in 1..=total {
        feed.apply_live(&q, older_closed(id + 100));
    }
    feed.clear();
    let all: Vec<EventDto> = (1..=total).map(|id| older_open(id + 100)).collect();
    feed.merge(all);
    let still_open = feed.cards().iter().filter(|c| c.ended_at.is_none()).count();
    // The oldest remembered close went; every other was kept across the clear.
    assert_eq!(still_open, 1);
    assert!(
        feed.cards()
            .iter()
            .find(|c| c.id == 101)
            .is_some_and(|c| c.ended_at.is_none())
    );
}

#[test]
fn an_open_card_the_socket_does_not_know_is_unconfirmed_once_a_snapshot_has_arrived() {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let open = |id: u64| ev(id, "cam-1", "motion", NOON - 60_000, None);
    // (snapshot ids, live message, card, unconfirmed)
    let mut feed = Feed::default();
    feed.first_page(page(vec![open(1)], None));
    assert!(
        !feed.open_unconfirmed(),
        "no snapshot yet: nothing to compare"
    );
    feed.apply_snapshot(&q, vec![open(2)], false);
    assert!(
        feed.open_unconfirmed(),
        "1 is open in the list, not at the snapshot"
    );
    // A live open message confirms it; a live close removes it from the set (and the card closes).
    feed.apply_live(&q, open(1));
    assert!(!feed.open_unconfirmed());
    // An open card that arrives from a first page after the snapshot.
    let mut late = Feed::default();
    late.apply_snapshot(&q, vec![open(2)], false);
    late.first_page(page(vec![open(2), open(3)], None));
    assert!(late.open_unconfirmed(), "3 closed before the snapshot");
    // A closed card is never unconfirmed.
    let mut done = Feed::default();
    done.apply_snapshot(&q, vec![], false);
    done.first_page(page(
        vec![ev(4, "cam-1", "motion", NOON - 60_000, Some(NOON))],
        None,
    ));
    assert!(!done.open_unconfirmed());
    // The set outlives a clear: the socket did not change with the filter.
    late.clear();
    late.first_page(page(vec![open(3)], None));
    assert!(late.open_unconfirmed());
}

#[test]
fn the_known_open_set_is_bounded_and_the_list_then_stops_checking() {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let open = |id: u64| ev(id, "cam-1", "motion", NOON - 60_000, None);
    let mut feed = Feed::default();
    let n = u64::try_from(MAX_KNOWN_OPEN).expect("cap");
    feed.apply_snapshot(&q, (1..=n).map(open).collect(), false);
    feed.first_page(page(vec![open(n + 5)], None));
    assert!(
        feed.open_unconfirmed(),
        "exactly at the cap it still checks"
    );
    feed.apply_live(&q, open(n + 1));
    assert!(!feed.open_unconfirmed(), "past the cap it cannot be sure");
    let mut huge = Feed::default();
    huge.apply_snapshot(&q, (1..=n + 1).map(open).collect(), false);
    huge.first_page(page(vec![open(n + 5)], None));
    assert!(!huge.open_unconfirmed());
}

#[test]
fn a_remembered_open_copy_never_overwrites_a_fresher_page_copy() {
    let (mut feed, q) = paged_feed();
    // An open event past the end is not shown and not remembered; its page copy later is the one that counts.
    feed.apply_live(&q, older_open(1));
    let mut fresh = older_open(1);
    fresh.sources = vec!["onvif".to_owned(), "frigate".to_owned()];
    feed.append(page(vec![fresh.clone()], None));
    assert_eq!(feed.cards()[1], fresh);
}

#[test]
fn a_live_close_takes_the_event_out_of_the_open_set_even_when_it_is_not_shown() {
    let (mut feed, q) = paged_feed();
    let total = u64::try_from(MAX_HELD).expect("cap") + 1;
    let open: Vec<EventDto> = (1..=total).map(|i| older_open(i + 100)).collect();
    // A snapshot taken under another filter: the ids are known open, none is listed.
    let other = Query::new(&filter(Some("other-cam"), None, Range::Last24h), NOON).expect("query");
    feed.apply_snapshot(&other, open, false);
    assert!(!feed.open_unconfirmed());
    for id in 1..=total {
        feed.apply_live(&q, older_closed(id + 100));
    }
    // The first close was forgotten (the cap), so its page copy stays open: but the socket said it closed.
    feed.append(page(vec![older_open(101)], None));
    assert!(feed.open_unconfirmed());
}

// ---- #325 r3: the requery base is read before the snapshot is merged ----

/// The reviewer's timeline: X opened at S-30 min and closes at S+5 min, W (closed, S-10 min) is the newest card, Z runs
/// S+1 h to S+1.1 h, and after a 3 h gap the snapshot holds only Y opened at S+3 h. Reading the base after the merge
/// would count from Y (S+2 h) and never fetch X's close or Z.
#[test]
fn the_requery_after_a_long_gap_counts_from_before_the_snapshot_merged() {
    let s = NOON;
    let min = 60_000;
    let q = Query::new(&Filter::default().with_range(Range::Any), s + 4 * HOUR).expect("query");
    let mut feed = Feed::default();
    feed.replace(page(
        vec![
            ev(2, "c", "motion", s - 10 * min, Some(s - 9 * min)),
            ev(1, "c", "motion", s - 30 * min, None),
        ],
        None,
    ));
    let stale = feed.apply_snapshot(&q, vec![ev(9, "c", "motion", s + 3 * HOUR, None)], true);
    assert!(stale, "X is open in the list and omitted by the snapshot");
    // Y is now the newest card; the base must still be the one from before the merge.
    assert_eq!(feed.newest_started(), Some(s + 3 * HOUR));
    let base = feed.take_requery_base().expect("a base");
    assert_eq!(base, s - 30 * min, "the omitted open card X is the oldest");
    let r = q.requery_from(Some(base), s + 4 * HOUR).expect("requery");
    let from = r.from_ms.expect("from");
    assert!(from <= s + 5 * min, "from {from} is after X's end");
    assert!(from <= s + HOUR, "from {from} is after Z's start");
    // Taken once: the next requery counts from what is unconfirmed (X is still open here), not from the saved base.
    assert_eq!(feed.take_requery_base(), Some(s - 30 * min));
    feed.apply_live(&q, ev(1, "c", "motion", s - 30 * min, Some(s + 5 * min)));
    assert_eq!(feed.take_requery_base(), Some(s + 3 * HOUR));
}

/// Mutation table for the base: the newest card before the merge, the oldest omitted open card, whichever is older; a
/// snapshot over an empty list has no base; two snapshots before one requery keep the older base.
#[test]
fn the_requery_base_is_the_older_of_the_newest_card_and_every_omitted_open_card() {
    let q = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    // Newest card older than the omitted open card: the newest card.
    let mut feed = Feed::default();
    feed.replace(page(
        vec![
            ev(2, "c", "motion", NOON - 10, Some(NOON - 5)),
            ev(1, "c", "motion", NOON - 100, None),
        ],
        None,
    ));
    feed.apply_snapshot(&q, vec![], true);
    assert_eq!(feed.take_requery_base(), Some(NOON - 100));
    // Open card newer than a closed card is omitted: the newest card (the open one) is the base, closed older ones do not count.
    let mut feed = Feed::default();
    feed.replace(page(
        vec![
            ev(2, "c", "motion", NOON, None),
            ev(1, "c", "motion", NOON - 100, Some(NOON - 50)),
        ],
        None,
    ));
    feed.apply_snapshot(&q, vec![ev(2, "c", "motion", NOON, None)], true);
    assert_eq!(feed.take_requery_base(), Some(NOON));
    // A snapshot over an empty list saves "from the filter's start", not the snapshot's own event.
    let mut empty = Feed::default();
    empty.mark_synced();
    empty.first_page(page(vec![], None));
    empty.apply_snapshot(&q, vec![ev(3, "c", "motion", NOON, None)], true);
    assert_eq!(
        empty.take_requery_base(),
        None,
        "empty before: the filter's start"
    );
    assert_eq!(empty.take_requery_base(), Some(NOON), "taken once");
    // Two snapshots before one requery: the older base wins, even when the second sees nothing omitted.
    let mut feed = Feed::default();
    feed.replace(page(vec![ev(1, "c", "motion", NOON - 100, None)], None));
    feed.apply_snapshot(&q, vec![ev(4, "c", "motion", NOON, None)], true);
    feed.apply_live(&q, ev(1, "c", "motion", NOON - 100, Some(NOON - 50)));
    feed.apply_snapshot(&q, vec![ev(4, "c", "motion", NOON, None)], true);
    assert_eq!(feed.take_requery_base(), Some(NOON - 100));
    // A filter change drops the pending base.
    feed.apply_snapshot(&q, vec![], true);
    feed.clear();
    assert_eq!(feed.take_requery_base(), None);
}

#[test]
fn a_requery_that_ends_with_more_on_the_server_marks_the_list_cut() {
    let mut feed = Feed::default();
    feed.replace(page(vec![ev(1, "c", "motion", NOON, Some(NOON + 1))], None));
    assert!(!feed.is_cut());
    feed.mark_cut();
    assert!(feed.is_cut());
    assert!(!feed.can_load_more());
}

/// The reviewer's native test: a snapshot that asks for no requery leaves no base; the next one, with a requery, counts
/// from the newest card before ITS merge (T1), not from the page's load.
#[test]
fn a_snapshot_without_a_requery_saves_no_base_for_the_next_one() {
    let q = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    let t0 = NOON - 8 * HOUR;
    let t1 = NOON;
    let mut feed = Feed::default();
    feed.mark_synced();
    feed.first_page(page(vec![ev(1, "c", "motion", t0, Some(t0 + 1))], None));
    assert!(!feed.apply_snapshot(&q, vec![], false));
    feed.apply_live(&q, ev(2, "c", "motion", t1, Some(t1 + 1)));
    assert!(
        feed.apply_snapshot(&q, vec![], true),
        "a reconnect after the first page: requery now"
    );
    assert_eq!(feed.take_requery_base(), Some(t1));
    // Without a requery and with nothing omitted, a pending base from before is not touched, and none is created.
    let mut feed = Feed::default();
    feed.mark_synced();
    feed.first_page(page(vec![ev(1, "c", "motion", t0, Some(t0 + 1))], None));
    feed.apply_snapshot(&q, vec![], false);
    assert_eq!(
        feed.take_requery_base(),
        Some(t0),
        "falls back to the newest card"
    );
}

/// The snapshot before the first page: its open card is unconfirmed, and the first page's requery counts from the card.
#[test]
fn a_base_with_nothing_saved_is_the_oldest_unconfirmed_open_card_or_the_newest_card() {
    let q = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    let mut feed = Feed::default();
    feed.apply_snapshot(&q, vec![], false);
    feed.first_page(page(
        vec![
            ev(9, "c", "motion", NOON - 10, None),
            ev(8, "c", "motion", NOON - 500, None),
            ev(7, "c", "motion", NOON - 900, Some(NOON - 800)),
        ],
        None,
    ));
    assert_eq!(
        feed.take_requery_base(),
        Some(NOON - 500),
        "the oldest unconfirmed open card"
    );
    let mut feed = Feed::default();
    feed.apply_snapshot(&q, vec![ev(8, "c", "motion", NOON - 500, None)], false);
    feed.first_page(page(
        vec![
            ev(9, "c", "motion", NOON - 10, None),
            ev(8, "c", "motion", NOON - 500, None),
            ev(7, "c", "motion", NOON - 900, Some(NOON - 800)),
        ],
        None,
    ));
    assert_eq!(
        feed.take_requery_base(),
        Some(NOON - 10),
        "8 is confirmed; 9 is the only open card the socket lacks"
    );
}

#[test]
fn the_end_of_a_requery_loop_is_decided_by_cursor_error_and_generation() {
    use RequeryEnd::{MarkCut, MarkCutAndRestoreBase, Nothing};
    for (cursor_left, errored, same, want) in [
        (false, false, true, Nothing),
        (true, false, true, MarkCut),
        (false, true, true, MarkCutAndRestoreBase),
        (true, true, true, MarkCutAndRestoreBase),
        (false, false, false, Nothing),
        (true, false, false, Nothing),
        (false, true, false, Nothing),
        (true, true, false, Nothing),
    ] {
        assert_eq!(
            requery_end(cursor_left, errored, same),
            want,
            "{cursor_left} {errored} {same}"
        );
    }
}

#[test]
fn a_restored_base_is_the_older_of_the_two_and_is_taken_once() {
    let mut feed = Feed::default();
    feed.first_page(page(vec![ev(1, "c", "motion", NOON, Some(NOON + 1))], None));
    feed.mark_requery_failed(Some(NOON - 5));
    feed.mark_requery_failed(Some(NOON - 3));
    assert_eq!(feed.clone().take_requery_base(), Some(NOON - 5));
    // A restored \"from the filter's start\" is older than any time.
    feed.mark_requery_failed(None);
    assert_eq!(feed.take_requery_base(), None);
    assert_eq!(feed.take_requery_base(), Some(NOON));
}

/// The reconnect over an empty list: the snapshot's own open event must not become the base; the requery counts from the
/// filter's start so the events that opened and closed early in the gap are fetched.
#[test]
fn a_snapshot_over_an_empty_list_leaves_the_filters_start_as_the_base() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(page(vec![], None));
    feed.mark_synced();
    assert!(feed.apply_snapshot(&q, vec![ev(9, "c", "motion", NOON, None)], true));
    assert_eq!(feed.newest_started(), Some(NOON));
    assert_eq!(feed.take_requery_base(), None);
}

// ---- #603: late first snapshot, "any time" gaps, a snapshot during a filter change, a failed requery ----

/// `requery_from`: no base is the filter's start (none at all for "any time"), a base counts from an hour before it, never
/// before the filter's start, and a kind keeps its seven-day span.
#[test]
fn a_requery_without_a_base_counts_from_the_filters_start() {
    let later = NOON + 48 * HOUR;
    let any = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    let r = any.requery_from(None, later).expect("requery");
    assert_eq!((r.from_ms, r.to_ms), (None, None), "any time: no from");
    let r = any.requery_from(Some(NOON), later).expect("requery");
    assert_eq!(r.from_ms, Some(NOON - HOUR));
    let day = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let r = day.requery_from(None, later).expect("requery");
    assert_eq!(r.from_ms, day.from_ms, "a preset: its own start");
    let r = day
        .requery_from(Some(NOON - 5 * DAY), later)
        .expect("requery");
    assert_eq!(r.from_ms, day.from_ms, "never before the filter's start");
    let kind = Query::new(&filter(None, Some("motion"), Range::Last7d), NOON).expect("query");
    let r = kind.requery_from(None, NOON + 20 * DAY).expect("requery");
    assert_eq!(r.to_ms, Some(NOON + 20 * DAY + KIND_REQUERY_SLACK_MS));
    assert_eq!(
        r.from_ms,
        r.to_ms.map(|to| to - MAX_KIND_SPAN_MS),
        "a kind keeps the span"
    );
}

/// The first snapshot ever, after the load's first page: an event that opened and closed between them is in neither, so the
/// snapshot says the list is stale and saves a base: the newest card, or the filter's start for an empty list.
#[test]
fn the_first_snapshot_after_the_first_page_asks_for_a_requery() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(page(
        vec![ev(1, "c", "motion", NOON - HOUR, Some(NOON - 1))],
        None,
    ));
    assert!(
        feed.apply_snapshot(&q, vec![], false),
        "late first snapshot"
    );
    assert_eq!(feed.take_requery_base(), Some(NOON - HOUR));
    // Over an empty list: the filter's start.
    let mut empty = Feed::default();
    empty.first_page(page(vec![], None));
    assert!(empty.apply_snapshot(&q, vec![], false));
    assert_eq!(empty.take_requery_base(), None);
    // Only the first: the second snapshot (no requery asked, nothing omitted) is quiet and saves nothing.
    assert!(!feed.apply_snapshot(&q, vec![], false));
    assert_eq!(
        feed.take_requery_base(),
        Some(NOON - HOUR),
        "the newest card, nothing saved"
    );
    // The first snapshot ever counts across loads: a clear and a new first page do not make the next snapshot a first.
    let mut again = Feed::default();
    again.mark_synced();
    again.first_page(page(vec![ev(1, "c", "motion", NOON, Some(NOON + 1))], None));
    again.clear();
    again.first_page(page(vec![ev(1, "c", "motion", NOON, Some(NOON + 1))], None));
    assert!(!again.apply_snapshot(&q, vec![], false));
}

/// A snapshot that arrives after a clear and before the first page must not requery against the empty list: it saves no
/// base and returns false, and the requery it needs is due once the first page is in, from the page's newest event (not the
/// list's, which a live arrival may have moved on).
#[test]
fn a_snapshot_between_a_clear_and_the_first_page_defers_its_requery() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.mark_synced();
    feed.first_page(page(vec![], None));
    feed.clear();
    assert!(!feed.apply_snapshot(&q, vec![ev(9, "c", "motion", NOON, None)], true));
    // A live arrival before the page.
    feed.apply_live(&q, ev(10, "c", "motion", NOON + HOUR, None));
    feed.first_page(page(
        vec![ev(
            1,
            "c",
            "motion",
            NOON - 3 * HOUR,
            Some(NOON - 3 * HOUR + 1),
        )],
        None,
    ));
    assert!(feed.take_deferred_requery());
    assert!(!feed.take_deferred_requery(), "once");
    assert_eq!(
        feed.take_requery_base(),
        Some(NOON - 3 * HOUR),
        "the page's newest event"
    );
    // An empty page: the filter's start.
    let mut feed = Feed::default();
    feed.mark_synced();
    assert!(!feed.apply_snapshot(&q, vec![], true));
    feed.first_page(page(vec![], None));
    assert!(feed.take_deferred_requery());
    assert_eq!(feed.take_requery_base(), None);
}

/// Which snapshots before the first page defer a requery: a reconnect's (`requery`), and the first ever (the page may have
/// been read before it); not a later snapshot that asks for none.
#[test]
fn only_a_reconnect_or_the_first_snapshot_defers_a_requery() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    for (synced, requery, deferred) in [
        (false, false, true),
        (false, true, true),
        (true, false, false),
        (true, true, true),
    ] {
        let mut feed = Feed::default();
        if synced {
            feed.mark_synced();
        }
        assert!(!feed.apply_snapshot(&q, vec![], requery));
        feed.first_page(page(vec![], None));
        assert_eq!(
            feed.take_deferred_requery(),
            deferred,
            "synced {synced}, requery {requery}"
        );
    }
    // A clear drops a deferred requery and the base it would have saved (a filter change keeps the requery: `restart`).
    let mut feed = Feed::default();
    feed.mark_synced();
    feed.apply_snapshot(&q, vec![], true);
    feed.clear();
    feed.first_page(page(vec![ev(2, "c", "motion", NOON, Some(NOON + 1))], None));
    assert!(!feed.take_deferred_requery());
    assert_eq!(feed.take_requery_base(), Some(NOON));
}

/// A failed requery cuts the list and keeps its base; a later requery that completes lifts that cut, not one a cap set.
#[test]
fn a_complete_requery_lifts_the_cut_a_failed_one_set() {
    let mut feed = Feed::default();
    feed.first_page(page(vec![ev(1, "c", "motion", NOON, Some(NOON + 1))], None));
    feed.mark_requery_failed(Some(NOON - 5));
    assert!(feed.is_cut());
    feed.requery_complete();
    assert!(!feed.is_cut(), "lifted");
    assert_eq!(
        feed.take_requery_base(),
        Some(NOON - 5),
        "the base is still pending for the retry"
    );
    // A cap's cut stays, with or without a failure.
    feed.mark_cut();
    feed.mark_requery_failed(None);
    feed.requery_complete();
    assert!(feed.is_cut());
    // A filter change lifts both.
    feed.mark_requery_failed(None);
    feed.clear();
    assert!(!feed.is_cut());
}

// ---- #603 round 2: the feed alone decides; no hour back for the first snapshot; never silently nothing ----

/// TEST-9: every order of (first page taken, a snapshot seen before, the socket's reconnect flag, an omitted open card):
/// the answer is "requery now" exactly when the first page is in and one of the reasons holds; before the page it is never
/// yes, and a snapshot that wants a requery defers it to `take_deferred_requery`.
#[test]
fn apply_snapshot_says_requery_now_only_after_the_first_page() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    for page_in in [false, true] {
        for seen_before in [false, true] {
            for reconnect in [false, true] {
                for omitted in [false, true] {
                    let mut feed = Feed::default();
                    if seen_before {
                        feed.mark_synced();
                    }
                    let open = ev(1, "c", "motion", NOON - HOUR, None);
                    let closed = ev(2, "c", "motion", NOON - 2 * HOUR, Some(NOON - HOUR));
                    if page_in {
                        let mut cards = vec![closed];
                        if omitted {
                            cards.push(open);
                        }
                        feed.first_page(page(cards, None));
                    }
                    let got = feed.apply_snapshot(&q, vec![], reconnect);
                    let late_first = page_in && !seen_before;
                    let want = page_in && (reconnect || late_first || omitted);
                    let label = format!(
                        "page {page_in} seen {seen_before} reconnect {reconnect} omitted {omitted}"
                    );
                    assert_eq!(got, want, "{label}");
                    if !page_in {
                        let deferred = reconnect || !seen_before;
                        feed.first_page(page(vec![], None));
                        assert_eq!(feed.take_deferred_requery(), deferred, "{label}");
                    }
                }
            }
        }
    }
}

/// A snapshot before the first page saves a base from the page, exact (no hour back): the page's newest event.
#[test]
fn a_deferred_requery_counts_from_the_pages_newest_event_without_lookback() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    assert!(!feed.apply_snapshot(&q, vec![], true));
    feed.first_page(page(
        vec![ev(
            1,
            "c",
            "motion",
            NOON - 3 * HOUR,
            Some(NOON - 3 * HOUR + 1),
        )],
        None,
    ));
    assert!(feed.take_deferred_requery());
    assert!(!feed.requery_lookback());
    assert_eq!(feed.take_requery_base(), Some(NOON - 3 * HOUR));
}

/// The lookback is the reconnect's: a reconnect's base keeps it, a late first snapshot's does not, the two together keep it
/// (the wider), and a failed requery's retry has it. TEST-8: kills a `lookback: false` / `true` constant.
#[test]
fn the_lookback_belongs_to_the_reconnect_and_is_taken_with_the_base() {
    let q = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    let cards = || {
        page(
            vec![ev(1, "c", "motion", NOON - HOUR, Some(NOON - 1))],
            None,
        )
    };
    let mut late = Feed::default();
    late.first_page(cards());
    assert!(late.apply_snapshot(&q, vec![], false));
    assert!(!late.requery_lookback(), "late first snapshot: exact");
    let mut both = late.clone();
    both.mark_synced();
    assert!(both.apply_snapshot(&q, vec![], true));
    assert!(both.requery_lookback(), "a reconnect on top: wide");
    let mut reconnect = Feed::default();
    reconnect.mark_synced();
    reconnect.first_page(cards());
    assert!(reconnect.apply_snapshot(&q, vec![], true));
    assert!(reconnect.requery_lookback());
    assert_eq!(reconnect.take_requery_base(), Some(NOON - HOUR));
    assert!(!reconnect.requery_lookback(), "taken with the base");
    late.mark_requery_failed(Some(NOON - HOUR));
    assert!(late.requery_lookback(), "a failed requery retries wide");
    let mut empty = Feed::default();
    empty.first_page(page(vec![], None));
    assert!(empty.apply_snapshot(&q, vec![], false));
    assert_eq!(empty.take_requery_base(), None, "the filter's start");
}

/// `requery_for` without lookback counts back only the slack; with it, an hour; and an unwritable base is dropped for
/// "any time" instead of making the requery vanish.
#[test]
fn requery_for_counts_back_the_slack_or_an_hour_and_never_vanishes() {
    let later = NOON + 48 * HOUR;
    let any = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    let exact = any.requery_for(Some(NOON), false, later).expect("requery");
    assert_eq!(exact.from_ms, Some(NOON - REQUERY_SLACK_MS));
    let wide = any.requery_for(Some(NOON), true, later).expect("requery");
    assert_eq!(wide.from_ms, Some(NOON - HOUR));
    for far in [4_102_444_800_000 + DAY, 900_000_000_000] {
        for lookback in [false, true] {
            let r = any
                .requery_for(Some(far), lookback, later)
                .expect("a requery is still written");
            assert_eq!(r.from_ms, None, "any time: no from for {far}");
        }
    }
    // A preset needs its `from`: an unwritable base gives no request, and the page marks the list cut (never silence).
    let day = Query::new(&filter(None, None, Range::Last24h), NOON).expect("query");
    assert!(
        day.requery_for(Some(4_102_444_800_000 + DAY), true, later)
            .is_none()
    );
}

/// Tests of the false alarms in the Recent list (#823, ADR 0017 section 7).
mod filtered {

    use super::*;

    const NOON: i64 = 1_768_478_400_000;
    const SEC: i64 = 1_000;

    fn ev(id: u64, start: i64, end: Option<i64>, verdict: &str) -> EventDto {
        EventDto {
            id,
            camera: "cam-1".to_owned(),
            kind: "motion".to_owned(),
            sources: vec!["onvif".to_owned()],
            started_at: start,
            ended_at: end,
            end_reason: end.map(|_| "stopped".to_owned()),
            truncated: false,
            verdict: Some(verdict.to_owned()),
            filter_reason: (verdict == "filtered").then(|| "usual_motion".to_owned()),
        }
    }

    fn before_noon(secs: i64) -> i64 {
        NOON.saturating_sub(secs.saturating_mul(SEC))
    }

    /// A closed event `ago` seconds before noon.
    fn closed(id: u64, ago: i64, verdict: &str) -> EventDto {
        let start = before_noon(ago);
        ev(id, start, Some(start.saturating_add(SEC)), verdict)
    }

    /// An open event `ago` seconds before noon.
    fn open(id: u64, ago: i64, verdict: &str) -> EventDto {
        ev(id, before_noon(ago), None, verdict)
    }

    fn page(events: Vec<EventDto>, next: Option<&str>) -> EventList {
        EventList {
            events,
            next_cursor: next.map(str::to_owned),
        }
    }

    fn query(show: Show) -> Query {
        Query::new(&Filter::default().with_show(show), NOON).expect("query")
    }

    /// A feed that shows `show`, whose first page was `events`, with a synced socket.
    fn feed(show: Show, events: Vec<EventDto>, next: Option<&str>) -> (Feed, Query) {
        let q = query(show);
        let mut feed = Feed::default();
        feed.restart(show);
        feed.mark_synced();
        feed.first_page(page(events, next));
        (feed, q)
    }

    fn ids(feed: &Feed) -> Vec<u64> {
        feed.cards().iter().map(|e| e.id).collect()
    }

    fn verdicts(feed: &Feed) -> Vec<(u64, &str)> {
        feed.cards()
            .iter()
            .map(|e| (e.id, e.verdict.as_deref().unwrap_or_default()))
            .collect()
    }

    // ---- the request ----

    #[test]
    fn the_list_asks_for_filtered_events_only_with_the_switch_and_a_requery_always() {
        let show = |q: &Query, cursor| {
            q.pairs(cursor)
                .into_iter()
                .filter(|(name, _)| *name == "show")
                .map(|(_, value)| value)
                .collect::<Vec<_>>()
        };
        let (off, on) = (query(Show::Shown), query(Show::All));
        for cursor in [None, Some("c")] {
            // Every page repeats the choice of the first: a cursor is bound to it.
            assert_eq!(show(&off, cursor), Vec::<String>::new());
            assert_eq!(show(&on, cursor), ["all"]);
        }
        for q in [&off, &on] {
            let requery = q.requery_from(Some(NOON), NOON).expect("requery");
            assert_eq!(show(&requery, None), ["all"]);
            assert_eq!(show(&requery, Some("c")), ["all"]);
        }
    }

    #[test]
    fn the_switch_is_off_at_first_and_survives_the_other_filters() {
        let f = Filter::default();
        assert_eq!(f.show(), Show::Shown);
        let on = f
            .with_show(Show::All)
            .with_camera(Some("cam-1"))
            .with_range(Range::Last7d)
            .with_kind(Some("motion"));
        assert_eq!(on.show(), Show::All);
        assert_eq!((on.camera(), on.kind()), (Some("cam-1"), Some("motion")));
        assert_eq!(on.with_show(Show::Shown).show(), Show::Shown);
    }

    // ---- what is a card ----

    /// Every way an event reaches the list, with the switch off and on, for every kind of verdict.
    #[test]
    fn a_filtered_event_is_a_card_only_with_the_switch_whichever_way_it_comes() {
        type Bring = fn(&mut Feed, &Query, EventDto);
        type Change = fn(&mut EventDto);
        let ways: [(&str, Bring); 5] = [
            ("first page", |f, _, e| f.first_page(page(vec![e], None))),
            ("next page", |f, _, e| f.append(page(vec![e], None))),
            ("requery", |f, _, e| {
                f.merge(vec![e]);
            }),
            ("snapshot", |f, q, e| {
                f.apply_snapshot(q, vec![e], false);
            }),
            ("live", |f, q, e| {
                f.apply_live(q, e);
            }),
        ];
        for (way, bring) in ways {
            for (verdict, off) in [
                ("filtered", false),
                ("none", true),
                ("real", true),
                ("something_new", true),
            ] {
                for (show, want) in [(Show::Shown, off), (Show::All, true)] {
                    let (mut f, q) = feed(show, vec![], None);
                    bring(&mut f, &q, open(1, 5, verdict));
                    assert_eq!(!f.cards().is_empty(), want, "{way} {verdict} {show:?}");
                }
            }
            // A server from before the verdicts, and a reason this page does not know.
            let changes: [Change; 3] = [
                |e| e.verdict = None,
                |e| e.filter_reason = Some("new_reason".to_owned()),
                |e| e.filter_reason = None,
            ];
            for change in changes {
                let (mut f, q) = feed(Show::Shown, vec![], None);
                let mut e = open(1, 5, "filtered");
                change(&mut e);
                bring(&mut f, &q, e);
                assert_eq!(ids(&f), [1], "{way}");
            }
        }
    }

    /// An event that the analysis of the video raised (#858) is one like any other: read, listed and filtered.
    #[test]
    fn an_event_of_the_analysis_is_listed_like_one_of_the_camera() {
        let read = |sources: &str, verdict: &str| -> EventDto {
            let text = format!(
                r#"{{"id":1,"camera":"cam-1","kind":"motion","sources":{sources},"started_at":{NOON},"ended_at":null,"end_reason":null,"truncated":false,"verdict":"{verdict}","filter_reason":null}}"#
            );
            serde_json::from_str(&text).expect("an event")
        };
        for sources in [r#"["onvif"]"#, r#"["analysis"]"#, r#"["onvif","analysis"]"#] {
            for verdict in ["none", "real"] {
                let (mut f, q) = feed(Show::Shown, vec![], None);
                f.apply_live(&q, read(sources, verdict));
                assert_eq!(ids(&f), [1], "{sources} {verdict}");
            }
            let (mut f, q) = feed(Show::Shown, vec![read(sources, "pending")], None);
            assert_eq!(ids(&f), [1], "{sources}");
            let mut hidden = read(sources, "filtered");
            hidden.filter_reason = Some("usual_motion".to_owned());
            f.apply_live(&q, hidden);
            assert_eq!(ids(&f), [0_u64; 0], "{sources}");
        }
    }

    #[test]
    fn a_live_event_leaves_when_it_is_filtered_and_comes_back_at_its_place() {
        for end in [None, Some(NOON - 19 * SEC)] {
            let at = |verdict: &str| ev(2, NOON - 20 * SEC, end, verdict);
            for back in ["none", "real"] {
                let (mut f, q) = feed(
                    Show::Shown,
                    vec![closed(3, 10, "none"), at("pending"), closed(1, 30, "none")],
                    None,
                );
                assert_eq!(ids(&f), [3, 2, 1], "a pending event of the list is shown");
                assert!(f.apply_live(&q, at("filtered")));
                assert_eq!(ids(&f), [3, 1]);
                assert!(!f.apply_live(&q, at("filtered")), "nothing to change");
                assert!(f.apply_live(&q, at(back)));
                assert_eq!(verdicts(&f), [(3, "none"), (2, back), (1, "none")]);
            }
        }
    }

    /// The oldest card leaves and comes back while pages remain: no page to come has it.
    #[test]
    fn an_event_from_a_page_that_was_read_comes_back_although_it_was_the_oldest_card() {
        let (mut f, q) = feed(
            Show::Shown,
            vec![closed(3, 10, "none"), closed(2, 20, "pending")],
            Some("more"),
        );
        f.apply_live(&q, closed(2, 20, "filtered"));
        assert_eq!(ids(&f), [3]);
        assert!(f.apply_live(&q, closed(2, 20, "none")));
        assert_eq!(ids(&f), [3, 2]);
        // The same when no card is left at all.
        let (mut f, q) = feed(Show::Shown, vec![closed(2, 20, "pending")], Some("more"));
        f.apply_live(&q, closed(2, 20, "filtered"));
        assert_eq!(f.cards(), []);
        assert!(
            !f.apply_live(&q, closed(1, 21, "none")),
            "a later page has it"
        );
        assert!(f.apply_live(&q, closed(2, 20, "real")));
        assert_eq!(ids(&f), [2]);
        // And after a second page the end of the pages is that page's.
        f.append(page(vec![closed(5, 40, "pending")], Some("more")));
        f.apply_live(&q, closed(5, 40, "filtered"));
        assert!(f.apply_live(&q, closed(5, 40, "none")));
        assert_eq!(ids(&f), [2, 1, 5], "that page should have had 1 too");
        // A new load starts from its own pages.
        f.restart(Show::Shown);
        f.first_page(page(vec![closed(9, 5, "none")], Some("more")));
        assert!(!f.apply_live(&q, closed(8, 30, "none")));
    }

    /// The socket tells before the store has written: a page read then still says what was true before.
    #[test]
    fn a_list_answer_never_takes_back_what_the_socket_told() {
        type Bring = fn(&mut Feed, EventDto);
        let ways: [Bring; 3] = [
            |f, e| f.first_page(page(vec![e], None)),
            |f, e| f.append(page(vec![e], None)),
            |f, e| {
                f.merge(vec![e]);
            },
        ];
        for bring in ways {
            let (mut f, q) = feed(Show::Shown, vec![closed(1, 20, "pending")], None);
            f.apply_live(&q, closed(1, 20, "filtered"));
            bring(&mut f, closed(1, 20, "pending"));
            assert_eq!(f.cards(), [], "it was filtered");
            bring(&mut f, open(1, 20, "pending"));
            assert_eq!(f.cards(), [], "an older copy still");
            f.apply_live(&q, closed(1, 20, "real"));
            bring(&mut f, closed(1, 20, "filtered"));
            assert_eq!(verdicts(&f), [(1, "real")]);
            // Over a filter change as well.
            f.apply_live(&q, closed(2, 10, "filtered"));
            f.restart(Show::Shown);
            bring(&mut f, closed(2, 10, "pending"));
            assert_eq!(f.cards(), []);
            f.restart(Show::All);
            bring(&mut f, closed(2, 10, "pending"));
            assert_eq!(verdicts(&f), [(2, "filtered")]);
        }
    }

    /// An event that is not in the list when its verdict comes: its page, read before that, must not show it as it was.
    #[test]
    fn a_verdict_for_an_event_that_is_not_listed_yet_is_applied_when_its_page_comes() {
        for told in [open(1, 60, "filtered"), closed(1, 60, "filtered")] {
            let (mut f, q) = feed(Show::Shown, vec![closed(2, 10, "none")], Some("more"));
            assert!(!f.apply_live(&q, told));
            f.append(page(vec![open(1, 60, "pending")], None));
            assert_eq!(ids(&f), [2]);
        }
        // A closed copy on the page gets the later verdict of a remembered close too.
        let (mut f, q) = feed(Show::Shown, vec![closed(2, 10, "none")], Some("more"));
        f.apply_live(&q, closed(1, 60, "real"));
        f.append(page(vec![closed(1, 60, "pending")], None));
        assert_eq!(verdicts(&f), [(2, "none"), (1, "real")]);
        // And one that another filter kept out.
        let (mut f, _) = feed(Show::Shown, vec![], None);
        let other = Query::new(&Filter::default().with_camera(Some("cam-9")), NOON).expect("query");
        f.apply_live(&other, closed(1, 60, "filtered"));
        f.restart(Show::Shown);
        f.first_page(page(vec![closed(1, 60, "pending")], None));
        assert_eq!(f.cards(), []);
    }

    #[test]
    fn the_remembered_verdicts_are_bounded_and_the_oldest_goes_first() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        let total = u64::try_from(MAX_JUDGED).expect("small") + 1;
        for id in 1..=total {
            f.apply_live(&q, closed(id, 60, "filtered"));
            // Told twice, remembered once.
            f.apply_live(&q, closed(id, 60, "filtered"));
        }
        f.merge((1..=total).map(|id| closed(id, 60, "pending")).collect());
        assert_eq!(ids(&f), [1]);
        // One that is told again is the newest.
        let (mut f, q) = feed(Show::Shown, vec![], None);
        for id in (1..total).chain([1, total]) {
            f.apply_live(&q, closed(id, 60, "filtered"));
        }
        f.merge((1..=total).map(|id| closed(id, 60, "pending")).collect());
        assert_eq!(ids(&f), [2]);
    }

    #[test]
    fn a_late_verdict_never_reopens_and_a_late_close_never_takes_back_a_verdict() {
        let (mut f, q) = feed(Show::All, vec![closed(1, 20, "pending")], None);
        f.apply_live(&q, open(1, 20, "filtered"));
        assert_eq!(verdicts(&f), [(1, "filtered")]);
        assert!(f.cards()[0].ended_at.is_some());
        let (mut f, q) = feed(Show::All, vec![open(1, 20, "real")], None);
        f.apply_live(&q, closed(1, 20, "pending"));
        assert_eq!(verdicts(&f), [(1, "real")]);
        assert!(f.cards()[0].ended_at.is_some());
    }

    // ---- the caps and the empty list ----

    #[test]
    fn hidden_events_use_up_no_card() {
        let mut f = Feed::default();
        let max = i64::try_from(MAX_CARDS).expect("small");
        // Newer than every other event, so they would push those out.
        let hidden = (0..50).map(|i| closed(10_000 + i, 1, "filtered"));
        let shown = (1..=max).map(|i| closed(u64::try_from(i).expect("small"), 100 + i, "none"));
        f.merge(hidden.chain(shown).collect());
        assert_eq!((f.cards().len(), f.is_cut()), (MAX_CARDS, false));
        f.merge(vec![closed(20_000, 5_000, "filtered")]);
        assert!(!f.is_cut());
        f.merge(vec![closed(20_001, 5_000, "none")]);
        assert!(f.is_cut(), "one that is shown does count");
    }

    #[test]
    fn an_empty_list_with_pages_to_come_is_loading_and_not_empty() {
        let (mut f, q) = feed(Show::Shown, vec![closed(1, 20, "pending")], Some("more"));
        assert_eq!(Notice::over(Load::Ready, &f, false), Notice::None);
        f.apply_live(&q, closed(1, 20, "filtered"));
        assert!(f.can_load_more(), "the page goes on reading");
        assert_eq!(Notice::over(Load::Ready, &f, false), Notice::Loading);
        // That page failed: the page says so at the button.
        assert_eq!(Notice::over(Load::Ready, &f, true), Notice::None);
        f.append(page(vec![], None));
        for failed in [false, true] {
            assert_eq!(Notice::over(Load::Ready, &f, failed), Notice::Empty);
            assert_eq!(Notice::over(Load::Failed, &f, failed), Notice::Failed);
            assert_eq!(Notice::over(Load::Loading, &f, failed), Notice::Loading);
        }
    }

    // ---- the wait for a verdict ----

    #[test]
    fn a_live_event_waits_for_its_verdict_and_then_shows_as_it_is() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        assert_eq!(PENDING_WAIT_MS, 1_500);
        assert_eq!(f.take_live(&q, open(1, 5, "pending")), Some(1));
        assert_eq!(f.cards(), []);
        // News of it while it is still being judged neither shows it nor starts another wait, wherever it comes from.
        assert_eq!(f.take_live(&q, open(1, 5, "pending")), None);
        f.merge(vec![open(1, 5, "pending")]);
        f.first_page(page(vec![open(1, 5, "pending")], None));
        assert_eq!(f.cards(), []);
        assert!(f.reveal(&q, 1));
        assert_eq!(verdicts(&f), [(1, "pending")]);
        assert!(!f.reveal(&q, 1), "once");
        // Shown now: later news does not hide it again.
        assert_eq!(f.take_live(&q, closed(1, 5, "pending")), None);
        assert_eq!(ids(&f), [1]);
    }

    #[test]
    fn a_verdict_ends_the_wait_at_once() {
        for (verdict, want) in [("real", vec![1]), ("none", vec![1]), ("filtered", vec![])] {
            let (mut f, q) = feed(Show::Shown, vec![], None);
            f.take_live(&q, open(1, 5, "pending"));
            assert_eq!(f.take_live(&q, open(1, 5, verdict)), None);
            assert_eq!(ids(&f), want, "{verdict}");
            assert!(!f.reveal(&q, 1), "the timer finds nothing to do");
            assert_eq!(ids(&f), want, "{verdict}");
        }
        // Without a verdict to wait for there is no wait.
        for verdict in ["none", "real", "something_new"] {
            let (mut f, q) = feed(Show::Shown, vec![], None);
            assert_eq!(f.take_live(&q, open(1, 5, verdict)), None);
            assert_eq!(ids(&f), [1]);
        }
    }

    #[test]
    fn a_close_during_the_wait_is_not_lost() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.take_live(&q, open(1, 5, "pending"));
        f.take_live(&q, closed(1, 5, "pending"));
        f.merge(vec![open(1, 5, "pending")]);
        f.reveal(&q, 1);
        assert!(f.cards()[0].ended_at.is_some());
    }

    /// A resync ends the waits: what the snapshot omits has closed meanwhile, and only a requery knows how.
    #[test]
    fn a_waiting_event_that_the_snapshot_omits_leads_to_a_requery() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.take_live(&q, open(1, 5, "pending"));
        assert!(f.apply_snapshot(&q, vec![], false));
        assert_eq!(ids(&f), [1]);
        // One that the snapshot has goes by the snapshot's verdict.
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.take_live(&q, open(1, 5, "pending"));
        assert!(!f.apply_snapshot(&q, vec![open(1, 5, "filtered")], false));
        assert_eq!(f.cards(), []);
    }

    #[test]
    fn a_wait_goes_on_over_a_filter_change_and_ends_by_the_new_filter() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.take_live(&q, open(1, 5, "pending"));
        f.restart(Show::Shown);
        f.first_page(page(vec![], None));
        let other = Query::new(&Filter::default().with_camera(Some("cam-9")), NOON).expect("query");
        let mut elsewhere = f.clone();
        assert!(!elsewhere.reveal(&other, 1));
        assert_eq!(elsewhere.cards(), []);
        assert!(f.reveal(&q, 1));
        assert_eq!(ids(&f), [1]);
    }

    #[test]
    fn past_the_cap_of_waiting_events_one_more_is_shown_at_once() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        let max = u64::try_from(MAX_WAITING).expect("small");
        for id in 1..=max {
            assert_eq!(f.take_live(&q, open(id, 5, "pending")), Some(id));
        }
        assert_eq!(f.cards(), []);
        assert_eq!(f.take_live(&q, open(max + 1, 5, "pending")), None);
        assert_eq!(ids(&f), [max + 1]);
    }

    /// An event that was judged leaves its place among the waiting, and one that another filter kept out while it was being
    /// judged is not taken for one that is known.
    #[test]
    fn a_wait_that_ended_makes_room_and_a_pending_event_of_another_filter_is_not_known() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        let max = u64::try_from(MAX_WAITING).expect("small");
        for id in 1..=max {
            f.take_live(&q, open(id, 5, "pending"));
            f.take_live(&q, open(id, 5, "filtered"));
        }
        assert_eq!(f.take_live(&q, open(max + 1, 5, "pending")), Some(max + 1));
        let other = Query::new(&Filter::default().with_camera(Some("cam-9")), NOON).expect("query");
        assert_eq!(f.take_live(&other, open(max + 2, 5, "pending")), None);
        assert_eq!(f.take_live(&q, open(max + 2, 5, "pending")), Some(max + 2));
    }

    /// A snapshot can add a card that is older than the pages read; its close is for the card, not for a page to come.
    #[test]
    fn a_card_older_than_the_pages_read_closes_and_leaves_like_any_other() {
        let start = || {
            let (mut f, q) = feed(Show::Shown, vec![closed(9, 10, "none")], Some("more"));
            f.apply_snapshot(&q, vec![open(1, 60, "pending")], false);
            assert_eq!(ids(&f), [9, 1]);
            (f, q)
        };
        let (mut f, q) = start();
        assert!(f.apply_live(&q, closed(1, 60, "pending")));
        assert!(f.cards()[1].ended_at.is_some());
        let (mut f, q) = start();
        assert!(f.apply_live(&q, open(1, 60, "filtered")));
        assert_eq!(ids(&f), [9]);
    }

    #[test]
    fn a_remembered_close_does_not_take_back_the_verdict_of_the_page() {
        let (mut f, q) = feed(Show::Shown, vec![closed(9, 10, "none")], Some("more"));
        f.apply_live(&q, closed(1, 60, "pending"));
        f.append(page(vec![open(1, 60, "real")], None));
        assert_eq!(verdicts(&f), [(9, "none"), (1, "real")]);
        assert!(f.cards()[1].ended_at.is_some());
    }

    // ---- a page that leaves out what the socket has told ----

    /// Another copy of `e` with this verdict.
    fn judged(e: &EventDto, verdict: &str) -> EventDto {
        ev(e.id, e.started_at, e.ended_at, verdict)
    }

    /// The page was read while event 5 was a false alarm, so it leaves it out; the socket then says it is none, and only then the
    /// page arrives.
    #[test]
    fn a_page_on_its_way_does_not_lose_an_event_that_stops_being_a_false_alarm() {
        for told in [closed(5, 60, "filtered"), open(5, 60, "filtered")] {
            for verdict in ["none", "real"] {
                for next in [None, Some("more")] {
                    let (mut f, q) = feed(Show::Shown, vec![closed(9, 10, "none")], Some("c"));
                    f.apply_live(&q, told.clone());
                    f.apply_live(&q, judged(&told, verdict));
                    assert_eq!(ids(&f), [9], "its page is still to come");
                    f.append(page(vec![closed(1, 90, "none")], next));
                    assert_eq!(
                        verdicts(&f),
                        [(9, "none"), (5, verdict), (1, "none")],
                        "{told:?} {next:?}"
                    );
                }
            }
        }
    }

    /// The list is loaded again before the store has the verdict that a card already shows.
    #[test]
    fn a_late_first_page_never_takes_back_the_verdict_of_a_card() {
        let e = closed(5, 60, "filtered");
        for show in [Show::Shown, Show::All] {
            for verdict in ["none", "real"] {
                let (mut f, q) = feed(Show::All, vec![e.clone()], None);
                f.apply_live(&q, judged(&e, verdict));
                f.restart(show);
                f.apply_live(&query(show), closed(9, 10, "none"));
                let late = if show == Show::All {
                    vec![e.clone()]
                } else {
                    vec![]
                };
                f.first_page(page(late, None));
                assert_eq!(verdicts(&f), [(9, "none"), (5, verdict)], "{show:?}");
            }
        }
        // The other direction: a known false alarm does not come back as one that is being checked.
        for show in [Show::Shown, Show::All] {
            let pending = closed(5, 60, "pending");
            let (mut f, q) = feed(Show::All, vec![pending.clone()], None);
            f.apply_live(&q, e.clone());
            f.restart(show);
            f.first_page(page(vec![pending], None));
            let want: &[(u64, &str)] = if show == Show::All {
                &[(5, "filtered")]
            } else {
                &[]
            };
            assert_eq!(verdicts(&f), want, "{show:?}");
        }
    }

    /// An open event's verdict that came with the snapshot counts as told too.
    #[test]
    fn a_late_first_page_never_takes_back_a_verdict_of_the_snapshot() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.apply_snapshot(&q, vec![open(5, 60, "real"), open(6, 50, "filtered")], true);
        assert_eq!(ids(&f), [5]);
        f.restart(Show::Shown);
        f.apply_live(&q, closed(9, 10, "none"));
        f.first_page(page(vec![open(6, 50, "pending")], None));
        assert_eq!(verdicts(&f), [(9, "none"), (5, "real")]);
    }

    /// When the video analysis stops, the server turns every false alarm of a camera that it still holds to none at once.
    #[test]
    fn a_burst_of_verdicts_while_a_page_is_on_its_way_loses_no_event() {
        let burst: Vec<EventDto> = (1..=300_u32)
            .map(|n| open(u64::from(n), 1_000 - i64::from(n), "filtered"))
            .collect();
        for first in [false, true] {
            let (mut f, q) = feed(
                Show::Shown,
                vec![closed(900, 10, "none")],
                (!first).then_some("c"),
            );
            for e in &burst {
                f.apply_live(&q, e.clone());
            }
            if first {
                f.restart(Show::Shown);
            }
            for e in &burst {
                f.apply_live(&q, judged(e, "none"));
            }
            if first {
                f.first_page(page(vec![closed(900, 10, "none")], None));
            } else {
                f.append(page(vec![closed(800, 2_000, "none")], None));
            }
            let shown: BTreeSet<u64> = ids(&f).into_iter().collect();
            assert!(
                burst.iter().all(|e| shown.contains(&e.id)),
                "first page: {first}, {} cards",
                shown.len()
            );
        }
    }

    /// Only what belongs on the pages read: not what a page to come brings, another filter keeps out, is a false alarm, is being
    /// checked, or is over by the socket without a word how.
    #[test]
    fn a_page_is_completed_only_with_what_belongs_on_it() {
        let q = query(Show::Shown).clone();
        let q = Query {
            camera: Some("cam-1".to_owned()),
            ..q
        };
        let load = |told: &EventDto, next: Option<&str>| {
            let mut f = Feed::default();
            f.restart(Show::Shown);
            f.mark_synced();
            f.first_page(page(vec![closed(2, 20, "none")], Some("c")));
            f.apply_snapshot(&q, vec![], false);
            f.apply_live(&q, told.clone());
            f.append(page(vec![closed(1, 90, "none")], next));
            (ids(&f), f.take_look_again(), f.take_look_again())
        };
        let ended = |e: EventDto, end: i64| EventDto {
            ended_at: Some(end),
            ..e
        };
        let elsewhere = EventDto {
            camera: "cam-2".to_owned(),
            ..closed(5, 60, "none")
        };
        let from = q.from_ms.expect("a range");
        let day = DAY / SEC;
        assert_eq!(
            load(&closed(5, 60, "none"), Some("d")),
            (vec![2, 5, 1], true, false)
        );
        // The last event of the pages read is a bound: older ones come with the next page, if there is one.
        assert_eq!(
            load(&closed(5, 91, "none"), Some("d")),
            (vec![2, 1], false, false)
        );
        assert_eq!(
            load(&closed(5, 91, "none"), None),
            (vec![2, 1, 5], true, false)
        );
        assert_eq!(load(&elsewhere, None), (vec![2, 1], false, false));
        for (end, want) in [(from, vec![2, 1, 5]), (from - 1, vec![2, 1])] {
            let old = ended(open(5, day + 60, "none"), end);
            assert_eq!(load(&old, None).0, want);
        }
        for verdict in ["filtered", "pending"] {
            assert_eq!(
                load(&closed(5, 60, verdict), None),
                (vec![2, 1], false, false)
            );
        }
        // It closed in a gap: the snapshot after it does not name it.
        let mut f = Feed::default();
        f.first_page(page(vec![closed(2, 20, "none")], Some("c")));
        f.apply_snapshot(&q, vec![open(5, 60, "none")], false);
        f.restart(Show::Shown);
        f.asks(&q);
        f.apply_snapshot(&q, vec![], true);
        f.first_page(page(vec![closed(2, 20, "none")], None));
        assert_eq!(ids(&f), [2]);
    }

    /// With the switch on, a false alarm that the list leaves out was deleted: it is not added.
    #[test]
    fn a_false_alarm_that_a_page_leaves_out_is_not_added() {
        let (mut f, q) = feed(Show::All, vec![], None);
        f.apply_live(&q, closed(5, 60, "filtered"));
        f.restart(Show::All);
        f.asks(&q);
        f.first_page(page(vec![], None));
        assert_eq!(f.cards(), []);
        assert!(!f.take_look_again());
    }

    /// Of several messages about an event the added card has the close and the latest verdict, whichever came last.
    #[test]
    fn an_added_event_is_all_that_was_told_of_it() {
        for told in [
            [open(5, 60, "real"), closed(5, 60, "none")],
            [closed(5, 60, "none"), open(5, 60, "real")],
        ] {
            let (mut f, q) = feed(Show::Shown, vec![closed(9, 10, "none")], Some("c"));
            for e in told {
                f.apply_live(&q, e);
            }
            f.append(page(vec![], None));
            assert_eq!(verdicts(&f), [(9, "none"), (5, "real")]);
            assert!(f.cards()[1].ended_at.is_some());
        }
    }

    /// Without a query it is not known whether the event belongs to the list: a requery that reaches it looks.
    #[test]
    fn a_page_without_a_known_query_leads_to_a_requery_instead() {
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.apply_live(&q, closed(5, 600, "real"));
        f.restart(Show::Shown);
        f.first_page(page(vec![closed(9, 10, "none")], None));
        assert_eq!(ids(&f), [9]);
        assert!(f.take_deferred_requery() && f.take_look_again());
        assert_eq!(f.take_requery_base(), Some(before_noon(10)));
        assert!(f.begin_repeat());
        assert_eq!(f.take_requery_base(), Some(before_noon(600)));
    }

    /// The memory can hold an event that the server has deleted since. It comes back for some seconds at most, and once.
    #[test]
    fn an_added_event_that_the_server_does_not_list_goes_again() {
        let e = closed(5, 600, "real");
        let load = || {
            let (mut f, q) = feed(Show::Shown, vec![], None);
            f.apply_live(&q, e.clone());
            f.restart(Show::Shown);
            f.asks(&q);
            f.first_page(page(vec![closed(9, 10, "none")], None));
            assert_eq!(ids(&f), [9, 5]);
            assert!(f.take_look_again() && f.has_unlisted());
            (f, q)
        };
        // The requery that is planned reaches it.
        let (mut f, q) = load();
        assert!(f.begin_repeat());
        let lookback = f.requery_lookback();
        let base = f.take_requery_base();
        assert_eq!((base, lookback), (Some(before_noon(600)), false));
        let r = q.requery_for(base, lookback, NOON).expect("requery");
        // A requery that runs earlier can still be ahead of the store: it does not decide.
        let early = f.deletable_in(Pass::First);
        f.drop_deleted(&r, &early, &BTreeSet::from([9]));
        assert_eq!((ids(&f), f.has_unlisted()), (vec![9, 5], true));
        let due = f.deletable_in(Pass::Repeat);
        f.drop_deleted(&r, &due, &BTreeSet::from([9]));
        assert_eq!((ids(&f), f.has_unlisted()), (vec![9], false));
        f.restart(Show::Shown);
        f.asks(&q);
        f.first_page(page(vec![closed(9, 10, "none")], None));
        assert_eq!((ids(&f), f.take_look_again()), (vec![9], false));

        // Listed: it stays, and no later requery takes it.
        let (mut f, _) = load();
        let due = f.deletable_in(Pass::Repeat);
        f.drop_deleted(&r, &due, &BTreeSet::from([5, 9]));
        assert_eq!((ids(&f), f.has_unlisted()), (vec![9, 5], false));
        let later = f.deletable_in(Pass::Repeat);
        f.drop_deleted(&r, &later, &BTreeSet::from([9]));
        assert_eq!(ids(&f), [9, 5]);

        // Told again while the requery runs, or open on the socket: the server has it.
        let (mut f, q) = load();
        let due = f.deletable_in(Pass::Repeat);
        f.apply_live(&q, e.clone());
        f.drop_deleted(&r, &due, &BTreeSet::from([9]));
        assert_eq!((ids(&f), f.has_unlisted()), (vec![9, 5], false));
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.apply_snapshot(&q, vec![open(5, 600, "real")], false);
        f.restart(Show::Shown);
        f.asks(&q);
        f.first_page(page(vec![closed(9, 10, "none")], None));
        let due = f.deletable_in(Pass::Repeat);
        f.drop_deleted(&r, &due, &BTreeSet::from([9]));
        assert_eq!(ids(&f), [9, 5]);
    }

    /// The store writes in the order the socket told. So an event that is not listed is deleted only if one is listed that began
    /// long after it ended; without one the store can be behind, for hours if its disk is full.
    #[test]
    fn an_added_event_is_dropped_only_when_the_store_is_past_it() {
        let slack = REQUERY_SLACK_MS / SEC;
        let hour = MAX_EVENT_DURATION_MS / SEC;
        let verdict_of = |added: &EventDto, later: Option<EventDto>, listed: bool| {
            let (mut f, q) = feed(Show::Shown, vec![], None);
            f.apply_snapshot(&q, vec![open(5, 9_000, "real")], false);
            f.apply_live(&q, added.clone());
            f.restart(Show::Shown);
            f.asks(&q);
            f.first_page(page(vec![], None));
            assert_eq!(ids(&f), [5]);
            // The socket no longer says it is open.
            f.apply_snapshot(&q, vec![], true);
            let due = f.deletable_in(Pass::Repeat);
            let found = later.iter().filter(|_| listed).map(|e| e.id).collect();
            f.merge(later.into_iter().collect());
            f.drop_deleted(&q, &due, &found);
            let shown = f.cards().iter().any(|c| c.id == 5);
            assert_eq!(
                f.has_unlisted(),
                shown,
                "still looked for while it is shown"
            );
            shown
        };
        // It ended 8,999 s before noon.
        let e = closed(5, 9_000, "real");
        assert!(verdict_of(&e, None, true), "nothing listed proves nothing");
        for (ago, kept) in [(8_999, true), (8_999 - slack, true), (8_998 - slack, false)] {
            assert_eq!(
                verdict_of(&e, Some(closed(6, ago, "none")), true),
                kept,
                "{ago}"
            );
            // A false alarm is no card, but the store has it.
            assert_eq!(
                verdict_of(&e, Some(closed(6, ago, "filtered")), true),
                kept,
                "{ago}"
            );
        }
        assert!(
            verdict_of(&e, Some(closed(6, 10, "none")), false),
            "told, but not listed"
        );
        // The newest that is listed decides.
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.apply_live(&q, e.clone());
        f.restart(Show::Shown);
        f.asks(&q);
        f.first_page(page(
            vec![closed(4, 9_100, "none"), closed(6, 10, "none")],
            None,
        ));
        let due = f.deletable_in(Pass::Repeat);
        f.drop_deleted(&q, &due, &BTreeSet::from([4, 6]));
        assert_eq!(ids(&f), [6, 4]);
        // How long an event lasted that closed unheard is not known: the longest there is.
        let unheard = open(5, 9_000, "real");
        for (ago, kept) in [(9_000 - hour - slack, true), (8_999 - hour - slack, false)] {
            assert_eq!(
                verdict_of(&unheard, Some(closed(6, ago, "none")), true),
                kept,
                "{ago}"
            );
        }
    }

    /// When an event comes that can prove it, the look is due again, once for each. An event that a page listed needs no look.
    #[test]
    fn a_new_event_long_after_an_added_one_makes_the_look_due_again() {
        let slack = REQUERY_SLACK_MS / SEC;
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.apply_live(&q, closed(5, 600, "real"));
        f.apply_live(&q, closed(4, 700, "real"));
        f.restart(Show::Shown);
        f.asks(&q);
        f.first_page(page(vec![closed(1, 9_000, "none")], None));
        assert!(f.take_look_again() && f.begin_repeat());
        assert_eq!(f.take_requery_base(), Some(before_noon(700)));
        f.apply_live(&q, open(6, 699 - slack, "none"));
        assert!(!f.take_look_again(), "too soon after both");
        for new in [open(7, 698 - slack, "none"), open(8, 10, "pending")] {
            f.apply_live(&q, new.clone());
            assert!(f.take_look_again(), "{new:?}");
            assert!(f.begin_repeat());
            assert_eq!(f.take_requery_base(), Some(before_noon(700)), "{new:?}");
            f.apply_live(&q, new.clone());
            f.apply_live(&q, judged(&new, "real"));
            assert!(!f.take_look_again(), "it is not new any more");
        }
        f.stop_looking();
        f.apply_live(&q, open(9, 5, "none"));
        assert!(!f.has_unlisted() && !f.take_look_again());
        assert_eq!(ids(&f), [9, 8, 7, 6, 5, 4, 1]);
    }

    /// The repeat that looks for added events: planned at once, or after the requery that runs; and an older plan gives way, as it
    /// could come too soon.
    #[test]
    fn the_look_for_added_events_is_planned_once_and_never_too_soon() {
        let mut r = Requeries::default();
        let first = r.plan_repeat().expect("planned");
        let second = r.plan_repeat().expect("planned");
        assert!(!r.is_newest(first) && r.is_newest(second));
        for pass in [Pass::First, Pass::Repeat] {
            assert!(r.start(pass));
            assert_eq!(r.plan_repeat(), None);
            let AfterRequery::RepeatLater(number) = r.ended(false) else {
                panic!("the repeat is planned when the requery has ended");
            };
            assert!(r.is_newest(number) && !r.is_newest(second));
            assert!(r.start(Pass::Repeat));
            assert_eq!(r.ended(true), AfterRequery::Nothing);
        }
    }

    /// A server that was set back to an older store gives the ids out again: what was told of the old event says nothing of the new.
    #[test]
    fn what_was_told_is_for_the_same_event_only() {
        let old = closed(5, 600, "filtered");
        let same = |verdict| judged(&old, verdict);
        let other_time = closed(5, 60, "pending");
        let other_camera = EventDto {
            camera: "cam-2".to_owned(),
            ..same("pending")
        };
        for (new, shown) in [
            (same("pending"), false),
            (other_time, true),
            (other_camera, true),
        ] {
            let (mut f, q) = feed(Show::Shown, vec![], None);
            f.apply_live(&q, old.clone());
            f.merge(vec![new.clone()]);
            assert_eq!(!f.cards().is_empty(), shown, "{new:?}");
            // The live one waits like any other that is being checked.
            let (mut f, q) = feed(Show::Shown, vec![], None);
            f.apply_live(&q, old.clone());
            assert_eq!(f.take_live(&q, new.clone()).is_some(), shown, "{new:?}");
            // The new one's own verdict takes the old one's place.
            f.apply_live(&q, judged(&new, "real"));
            f.restart(Show::Shown);
            f.asks(&q);
            f.first_page(page(vec![], None));
            assert_eq!(f.cards().len(), usize::from(q.matches_live(&new)));
        }
        // The memory holds one of the two, the one told last, with its own verdict.
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.apply_live(&q, closed(5, 600, "real"));
        f.restart(Show::Shown);
        f.apply_live(&q, closed(5, 60, "filtered"));
        f.restart(Show::Shown);
        f.first_page(page(vec![closed(5, 60, "pending")], None));
        assert_eq!(f.cards(), []);
        // Nor does the close of the old one end the new one.
        let (mut f, q) = feed(Show::Shown, vec![closed(9, 10, "none")], Some("c"));
        f.apply_live(&q, closed(5, 600, "pending"));
        f.append(page(vec![open(5, 60, "none")], None));
        assert_eq!(f.cards()[1].ended_at, None);
    }

    // ---- how far back ----

    /// Motion of an event that waited 40 s for its place stops at once; it closes after the longest hold (60 s), and its verdict
    /// changes at the last moment (30 s later). The page was read just before that.
    #[test]
    fn a_requery_without_lookback_reaches_an_event_whose_verdict_came_at_the_last_moment() {
        assert_eq!(REQUERY_SLACK_MS, 130_000);
        let (mut f, q) = feed(Show::Shown, vec![closed(9, 0, "none")], None);
        let base = f.take_requery_base();
        let r = q.requery_for(base, false, NOON).expect("requery");
        let ended = |ago: i64| {
            let end = before_noon(ago);
            ev(1, end - SEC, Some(end), "none")
        };
        assert!(r.spans(&ended(130)));
        assert!(!r.spans(&ended(131)));
    }

    /// What the socket told of an event's end stays told: no page that was read before it shows the event as ongoing, whatever its
    /// verdict and however often the list is loaded.
    #[test]
    fn a_late_page_never_reopens_an_event_that_the_socket_closed() {
        for verdict in ["pending", "none", "real"] {
            for further in [false, true] {
                let (mut f, q) = feed(Show::Shown, vec![open(5, 60, verdict)], None);
                let end = closed(5, 60, verdict);
                f.apply_live(&q, end.clone());
                for _ in 0..2 {
                    f.restart(Show::Shown);
                    f.asks(&q);
                    let late = page(vec![open(5, 60, verdict)], None);
                    if further {
                        f.first_page(page(vec![closed(9, 10, "none")], Some("c")));
                        f.append(late);
                    } else {
                        f.first_page(late);
                    }
                    assert_eq!(f.cards().last(), Some(&end), "{verdict} {further}");
                }
            }
        }
    }

    /// The same for an event that was no card when the socket closed it: another filter kept it out, or it was a false alarm.
    #[test]
    fn a_close_told_while_the_event_was_no_card_is_kept_for_the_next_load() {
        for verdict in ["pending", "none", "filtered"] {
            for camera in ["cam-1", "cam-2"] {
                let of = |e: EventDto| EventDto {
                    camera: camera.to_owned(),
                    ..e
                };
                let mut f = Feed::default();
                f.restart(Show::Shown);
                f.mark_synced();
                let q = Query {
                    camera: Some("cam-1".to_owned()),
                    ..query(Show::Shown)
                };
                f.first_page(page(vec![], None));
                f.apply_live(&q, of(open(5, 60, verdict)));
                let end = of(closed(5, 60, verdict));
                f.apply_live(&q, end.clone());
                f.restart(Show::All);
                f.asks(&query(Show::All));
                f.first_page(page(vec![of(open(5, 60, verdict))], None));
                f.reveal(&query(Show::All), 5);
                assert_eq!(f.cards(), [end], "{verdict} {camera}");
            }
        }
    }

    /// An id that a restored server gives out again: the new event is listed beside the old card, which is not changed.
    #[test]
    fn a_reused_id_hides_no_event_behind_a_card_or_a_waiting_one() {
        let old = closed(5, 600, "real");
        let new = open(5, 60, "none");
        let elsewhere = EventDto {
            camera: "cam-2".to_owned(),
            ..old.clone()
        };
        for new in [new, elsewhere] {
            let (mut f, q) = feed(Show::Shown, vec![old.clone()], None);
            f.apply_live(&q, new.clone());
            assert_eq!(f.cards().len(), 2, "{new:?}");
            assert!(f.cards().contains(&old) && f.cards().contains(&new));
        }
        // Being judged, it waits like any other; and a waiting one is not taken for it.
        let (mut f, q) = feed(Show::Shown, vec![old.clone()], None);
        let checked = open(5, 60, "pending");
        assert_eq!(f.take_live(&q, checked.clone()), Some(5));
        assert_eq!(f.cards(), std::slice::from_ref(&old));
        let newest = open(5, 30, "pending");
        assert_eq!(f.take_live(&q, newest.clone()), Some(5));
        f.apply_live(&q, judged(&newest, "real"));
        assert_eq!(f.cards(), [judged(&newest, "real"), old.clone()]);
        assert!(f.reveal(&q, 5));
        assert_eq!(f.cards(), [judged(&newest, "real"), checked, old]);
        // The memory adds the new one although the old one is a card.
        let (mut f, q) = feed(Show::Shown, vec![], None);
        f.apply_live(&q, open(5, 60, "none"));
        f.restart(Show::Shown);
        f.asks(&q);
        f.first_page(page(vec![closed(5, 600, "real")], None));
        assert_eq!(f.cards().len(), 2);
    }

    /// The requery owed after a gap goes over to the next load when the filter changes before the page it waited for; and a repeat
    /// that comes due while a page is on its way follows the page.
    #[test]
    fn a_requery_that_is_owed_survives_a_filter_change_and_a_page_on_its_way() {
        let (mut f, q) = feed(Show::Shown, vec![closed(1, 60, "none")], None);
        f.restart(Show::Shown);
        f.apply_snapshot(&q, vec![], true);
        for _ in 0..2 {
            f.restart(Show::All);
        }
        f.first_page(page(vec![closed(1, 60, "none")], None));
        assert!(f.take_deferred_requery() && !f.take_deferred_requery());
        assert_eq!(f.take_requery_base(), Some(before_noon(60)));
        // Without a gap nothing is owed.
        f.restart(Show::Shown);
        f.first_page(page(vec![], None));
        assert!(!f.take_deferred_requery());

        f.restart(Show::Shown);
        assert!(!f.begin_repeat());
        f.first_page(page(vec![], None));
        assert!(f.take_deferred_requery());
    }

    // ---- what the server deleted ----

    #[test]
    fn a_complete_requery_takes_out_the_filtered_events_it_does_not_list() {
        let hour = 3_600;
        let (mut f, q) = feed(
            Show::All,
            vec![
                open(9, 1, "pending"),
                closed(8, 10, "filtered"),
                closed(7, 20, "filtered"),
                closed(6, 30, "pending"),
                open(5, 40, "pending"),
                closed(4, 50, "none"),
                closed(3, 60, "real"),
                closed(2, 2 * hour, "filtered"),
            ],
            None,
        );
        // 9 is open on the socket, 5 is not (it closed in the gap).
        f.apply_snapshot(&q, vec![open(9, 1, "pending")], true);
        let deletable = f.deletable();
        assert_eq!(deletable, BTreeSet::from([8, 7, 6, 5, 2]));
        let requery = q
            .requery_for(Some(NOON - SEC), true, NOON)
            .expect("requery");
        // 8 is listed. Meanwhile 6 turned out to be real.
        f.apply_live(&q, closed(6, 30, "real"));
        f.drop_deleted(&requery, &deletable, &BTreeSet::from([8]));
        // 7 and 5 are gone; 2 is older than what the requery asked for, 4 and 3 are not the kind the server deletes that way.
        assert_eq!(ids(&f), [9, 8, 6, 4, 3, 2]);
        // An event that came during the requery is not in its answer and stays.
        f.apply_live(&q, closed(10, 0, "filtered"));
        f.drop_deleted(&requery, &deletable, &BTreeSet::from([8]));
        assert_eq!(ids(&f)[0], 10);
    }

    #[test]
    fn an_event_after_the_end_of_the_requery_is_not_missing_from_it() {
        let filter = Filter::default()
            .with_kind(Some("motion"))
            .with_show(Show::All);
        let q = Query::new(&filter, NOON).expect("query");
        let requery = q.requery_from(Some(NOON), NOON).expect("requery");
        let to = requery.to_ms.expect("a kind has an end");
        let mut f = Feed::default();
        f.restart(Show::All);
        f.merge(vec![
            ev(1, to - 1, Some(to), "filtered"),
            ev(2, to, Some(to + 1), "filtered"),
        ]);
        let deletable = f.deletable();
        f.drop_deleted(&requery, &deletable, &BTreeSet::new());
        assert_eq!(ids(&f), [2]);
    }

    // ---- the repeat of a requery ----

    #[test]
    fn a_requery_after_a_gap_is_repeated_once() {
        let mut r = Requeries::default();
        r.missed();
        assert!(r.start(Pass::First));
        let AfterRequery::RepeatLater(number) = r.ended(false) else {
            panic!("not repeated");
        };
        assert!(r.is_newest(number));
        assert!(r.start(Pass::Repeat));
        // Whatever it finds.
        assert_eq!(r.ended(true), AfterRequery::Nothing);
    }

    #[test]
    fn a_requery_without_a_gap_is_repeated_only_if_a_verdict_can_still_change() {
        let mut r = Requeries::default();
        assert!(r.start(Pass::First));
        assert_eq!(r.ended(false), AfterRequery::Nothing);
        assert!(r.start(Pass::First));
        assert!(matches!(r.ended(true), AfterRequery::RepeatLater(_)));
        for (verdict, want) in [
            ("pending", true),
            ("filtered", true),
            ("none", false),
            ("real", false),
        ] {
            assert_eq!(
                unsettled(&[closed(2, 9, "none"), closed(1, 10, verdict)]),
                want,
                "{verdict}"
            );
        }
        assert!(!unsettled(&[]));
    }

    #[test]
    fn requeries_run_one_at_a_time_and_only_the_last_plans_the_repeat() {
        let mut r = Requeries::default();
        r.missed();
        assert!(r.start(Pass::First));
        assert!(!r.start(Pass::First) && !r.start(Pass::First));
        assert_eq!(r.ended(true), AfterRequery::RunAgain, "one for both");
        assert!(r.start(Pass::First));
        let AfterRequery::RepeatLater(first) = r.ended(false) else {
            panic!("the repeat was forgotten");
        };
        // Another gap before the repeat is due: its own repeat replaces it.
        r.missed();
        assert!(r.start(Pass::First));
        let AfterRequery::RepeatLater(second) = r.ended(false) else {
            panic!("not repeated");
        };
        assert!(!r.is_newest(first) && r.is_newest(second));
    }

    #[test]
    fn the_repeat_counts_from_the_oldest_base_kept_for_it() {
        let start = || feed(Show::Shown, vec![closed(1, 5, "none")], None).0;
        // Nothing kept: from the newest card, as ever.
        let mut f = start();
        assert!(f.begin_repeat());
        assert_eq!(
            (f.requery_lookback(), f.take_requery_base()),
            (false, Some(NOON - 5 * SEC))
        );
        // Two kept: the older one, with the lookback of either.
        let mut f = start();
        f.keep_repeat_base(Some(NOON - 100 * SEC), true);
        f.keep_repeat_base(Some(NOON - 50 * SEC), false);
        assert!(f.begin_repeat());
        assert_eq!(
            (f.requery_lookback(), f.take_requery_base()),
            (true, Some(NOON - 100 * SEC))
        );
        assert!(f.begin_repeat());
        assert_eq!(f.take_requery_base(), Some(NOON - 5 * SEC), "used once");
        // The filter's start.
        let mut f = start();
        f.keep_repeat_base(None, false);
        assert!(f.begin_repeat());
        assert_eq!(f.take_requery_base(), None);
        // A new load: its first page is read later than the requery was, and until it is here nothing is repeated.
        let mut f = start();
        f.keep_repeat_base(Some(NOON - 100 * SEC), true);
        f.restart(Show::Shown);
        assert!(!f.begin_repeat());
        f.first_page(page(vec![closed(1, 5, "none")], None));
        assert!(f.begin_repeat());
        assert_eq!(f.take_requery_base(), Some(NOON - 5 * SEC));
    }

    /// The case the repeat is for (the last review of #821): an event is judged real just before the page reconnects. The snapshot
    /// covers the change but leaves the closed event out, and the list has not been written yet.
    #[test]
    fn a_verdict_just_before_the_snapshot_is_found_by_the_repeat() {
        let (mut f, q) = feed(Show::Shown, vec![closed(1, 60, "none")], None);
        assert!(f.apply_snapshot(&q, vec![], true));
        let lookback = f.requery_lookback();
        let base = f.take_requery_base();
        let first = q.requery_for(base, lookback, NOON).expect("requery");
        f.merge(vec![closed(2, 30, "filtered"), closed(1, 60, "none")]);
        f.keep_repeat_base(base, lookback);
        assert_eq!(ids(&f), [1]);
        assert!(f.begin_repeat());
        let lookback = f.requery_lookback();
        let second = q.requery_for(f.take_requery_base(), lookback, NOON);
        assert_eq!(second, Some(first), "the same span again");
        f.merge(vec![closed(2, 30, "none"), closed(1, 60, "none")]);
        assert_eq!(ids(&f), [2, 1]);
    }

    // ---- a refused cursor ----

    /// Once after each thing the user does, whatever is answered in between: pages that were read do not count as such.
    #[test]
    fn a_refused_cursor_reads_the_list_again_once() {
        let refused = ApiError::Status(400);
        let mut rereads = Rereads::default();
        assert_eq!(rereads.page_failed(&refused), PageFailure::ReadAgain);
        for _ in 0..3 {
            assert_eq!(rereads.page_failed(&refused), PageFailure::Say);
        }
        rereads.user_acted();
        assert_eq!(rereads.page_failed(&refused), PageFailure::ReadAgain);
        assert_eq!(rereads.page_failed(&refused), PageFailure::Say);
        rereads.user_acted();
        for error in [
            ApiError::Status(500),
            ApiError::Status(503),
            ApiError::Unauthenticated,
            ApiError::Decode,
        ] {
            assert_eq!(rereads.page_failed(&error), PageFailure::Say);
        }
        assert_eq!(
            rereads.page_failed(&refused),
            PageFailure::ReadAgain,
            "another failure does not use it up"
        );
    }

    // ---- every order ----

    #[cfg(not(target_arch = "wasm32"))]
    mod orders {
        use proptest::prelude::*;

        use super::*;

        /// What the server knows of an event, one state per change, and how many of them its list has.
        struct Row {
            states: Vec<EventDto>,
            listed: usize,
        }

        #[derive(Debug, Clone)]
        enum Op {
            Open(bool),
            Close(usize),
            Judge(usize, u8),
            /// The list catches up with everything.
            Write,
            Reveal(usize),
            Gap,
            Resync,
            /// Asks for the next page.
            NextPage,
            /// Asks for the first page of a new load, with the switch the other way.
            Switch,
            /// The server reads the list for the request that is on its way.
            Read,
            /// The answer to it arrives.
            Deliver,
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                4 => any::<bool>().prop_map(Op::Open),
                3 => (0usize..12).prop_map(Op::Close),
                6 => (0usize..12, 0u8..3).prop_map(|(i, v)| Op::Judge(i, v)),
                2 => Just(Op::Write),
                2 => (0usize..12).prop_map(Op::Reveal),
                1 => Just(Op::Gap),
                2 => Just(Op::Resync),
                2 => Just(Op::NextPage),
                1 => Just(Op::Switch),
                4 => Just(Op::Read),
                3 => Just(Op::Deliver),
            ]
        }

        /// Only what happens while the socket is up.
        fn op_without_a_gap() -> impl Strategy<Value = Op> {
            op().prop_filter("a gap leads to a requery", |op| {
                !matches!(op, Op::Gap | Op::Resync)
            })
        }

        /// A page that was asked for: with which cursor, and the answer once the server has read it.
        struct Request {
            cursor: Option<String>,
            answer: Option<EventList>,
        }

        struct World {
            rows: Vec<Row>,
            feed: Feed,
            q: Query,
            connected: bool,
            /// At most one, as on the page: a load drops the request of the one before.
            on_its_way: Option<Request>,
        }

        const PAGE: usize = 3;

        /// The id of the event in row `i`.
        fn id_of(i: usize) -> u64 {
            u64::try_from(i).expect("small").saturating_add(1)
        }

        impl World {
            fn list(&self, q: &Query, after: Option<&str>) -> EventList {
                let after = after.map(|c| {
                    let (at, id) = c.split_once('/').expect("cursor");
                    (
                        at.parse::<i64>().expect("at"),
                        id.parse::<u64>().expect("id"),
                    )
                });
                let mut rows: Vec<EventDto> = self
                    .rows
                    .iter()
                    .filter_map(|r| r.states[..r.listed].last().cloned())
                    .filter(|e| q.spans(e))
                    .filter(|e| q.show == Show::All || e.verdict.as_deref() != Some("filtered"))
                    .filter(|e| after.is_none_or(|end| (e.started_at, e.id) < end))
                    .collect();
                rows.sort_by_key(|e| std::cmp::Reverse((e.started_at, e.id)));
                let more = rows.len() > PAGE;
                rows.truncate(PAGE);
                let next = rows
                    .last()
                    .filter(|_| more)
                    .map(|e| format!("{}/{}", e.started_at, e.id));
                EventList {
                    events: rows,
                    next_cursor: next,
                }
            }

            fn load(&mut self, show: Show) {
                self.q = Query {
                    show,
                    to_ms: None,
                    ..self.q.clone()
                };
                self.feed.restart(show);
                self.feed.asks(&self.q);
                self.on_its_way = Some(Request {
                    cursor: None,
                    answer: None,
                });
            }

            fn read(&mut self) {
                if let Some(mut request) = self.on_its_way.take() {
                    if request.answer.is_none() {
                        request.answer = Some(self.list(&self.q, request.cursor.as_deref()));
                    }
                    self.on_its_way = Some(request);
                }
            }

            fn deliver(&mut self) {
                let read = self.on_its_way.take_if(|r| r.answer.is_some());
                let Some(Request {
                    cursor,
                    answer: Some(answer),
                }) = read
                else {
                    return;
                };
                if cursor.is_some() {
                    self.feed.append(answer);
                    return;
                }
                self.feed.first_page(answer);
                let deferred = self.feed.take_deferred_requery();
                if self.feed.open_unconfirmed() || deferred {
                    self.requery();
                }
            }

            /// What is on its way arrives, the waits are over and every page is read.
            fn come_to_rest(&mut self) {
                for i in 0..self.rows.len() {
                    self.run(&Op::Reveal(i));
                }
                while self.on_its_way.is_some() || self.feed.next().is_some() {
                    self.run(&Op::NextPage);
                    self.read();
                    self.deliver();
                }
            }

            /// What the server knows and would show, newest first.
            fn want(&self) -> Vec<EventDto> {
                self.rows
                    .iter()
                    .rev()
                    .filter_map(|r| r.states.last().cloned())
                    .filter(|e| {
                        self.q.show == Show::All || e.verdict.as_deref() != Some("filtered")
                    })
                    .collect()
            }

            /// The page as it stands when its first page and the snapshot have come.
            fn start() -> Self {
                let mut w = Self {
                    rows: Vec::new(),
                    feed: Feed::default(),
                    q: query(Show::Shown),
                    connected: false,
                    on_its_way: None,
                };
                w.load(Show::Shown);
                w.read();
                w.deliver();
                w.snapshot(false);
                w
            }

            fn requery(&mut self) {
                let lookback = self.feed.requery_lookback();
                let base = self.feed.take_requery_base();
                let deletable = self.feed.deletable();
                let r = self.q.requery_for(base, lookback, NOON).expect("requery");
                let (mut cursor, mut found) = (None, BTreeSet::new());
                loop {
                    let list = self.list(&r, cursor.as_deref());
                    found.extend(list.events.iter().map(|e| e.id));
                    self.feed.merge(list.events);
                    cursor = list.next_cursor;
                    if cursor.is_none() {
                        break;
                    }
                }
                self.feed.keep_repeat_base(base, lookback);
                self.feed.requery_complete();
                self.feed.drop_deleted(&r, &deletable, &found);
            }

            fn change(&mut self, i: usize, change: impl Fn(&EventDto) -> Option<EventDto>) {
                let Some(row) = self.rows.get_mut(i) else {
                    return;
                };
                let Some(new) = row.states.last().and_then(change) else {
                    return;
                };
                row.states.push(new.clone());
                if self.connected {
                    self.feed.apply_live(&self.q, new);
                }
            }

            fn snapshot(&mut self, gap: bool) {
                self.connected = true;
                let open = self
                    .rows
                    .iter()
                    .filter_map(|r| r.states.last().cloned())
                    .filter(|e| e.ended_at.is_none())
                    .collect();
                if self.feed.apply_snapshot(&self.q, open, gap) {
                    self.requery();
                }
            }

            fn run(&mut self, op: &Op) {
                match *op {
                    Op::Open(judged) => {
                        let id = id_of(self.rows.len());
                        let start = NOON
                            .saturating_add(i64::try_from(id).expect("small").saturating_mul(SEC));
                        let e = ev(id, start, None, if judged { "pending" } else { "none" });
                        self.rows.push(Row {
                            states: Vec::new(),
                            // The store has a new event at once here; only its changes come late.
                            listed: 1,
                        });
                        let row = self.rows.last_mut().expect("pushed");
                        row.states.push(e.clone());
                        if self.connected {
                            self.feed.apply_live(&self.q, e);
                        }
                    }
                    Op::Close(i) => self.change(i, |e| {
                        e.ended_at.is_none().then(|| EventDto {
                            ended_at: Some(e.started_at.saturating_add(SEC)),
                            end_reason: Some("stopped".to_owned()),
                            ..e.clone()
                        })
                    }),
                    Op::Judge(i, to) => self.change(i, |e| {
                        let to = ["filtered", "none", "real"][usize::from(to)];
                        let allowed = matches!(
                            (e.verdict.as_deref(), to),
                            (Some("pending"), _)
                                | (Some("none"), "real")
                                | (Some("filtered"), "none" | "real")
                        );
                        allowed.then(|| EventDto {
                            verdict: Some(to.to_owned()),
                            filter_reason: (to == "filtered").then(|| "streak".to_owned()),
                            ..e.clone()
                        })
                    }),
                    Op::Write => {
                        for row in &mut self.rows {
                            row.listed = row.states.len();
                        }
                    }
                    Op::Reveal(i) => {
                        let id = id_of(i);
                        self.feed.reveal(&self.q, id);
                    }
                    Op::Gap => self.connected = false,
                    Op::Resync => self.snapshot(true),
                    Op::NextPage => {
                        if self.on_its_way.is_none() {
                            self.on_its_way = self.feed.next().map(|cursor| Request {
                                cursor: Some(cursor.to_owned()),
                                answer: None,
                            });
                        }
                    }
                    Op::Read => self.read(),
                    Op::Deliver => self.deliver(),
                    Op::Switch => {
                        let show = match self.q.show {
                            Show::Shown => Show::All,
                            Show::All => Show::Shown,
                        };
                        self.load(show);
                    }
                }
            }
        }

        /// Runs `ops`, brings the socket back, lets the store catch up and the repeat run, and compares the list with the server's.
        fn with_a_gap_at_the_end(ops: &[Op]) -> Result<(), TestCaseError> {
            let mut w = World::start();
            for op in ops {
                w.run(op);
                if w.q.show == Show::Shown {
                    prop_assert!(w.feed.cards().iter().all(|c| !Verdict::of(c).is_filtered()));
                }
            }
            w.read();
            w.deliver();
            w.run(&Op::Resync);
            w.run(&Op::Write);
            prop_assert!(w.feed.begin_repeat());
            w.requery();
            w.come_to_rest();
            prop_assert_eq!(w.feed.cards(), &w.want()[..]);
            Ok(())
        }

        /// Runs `ops` and compares the list, with ends and verdicts, with the server's. Nothing at the end heals a miss:
        /// no gap, no requery, and the store is as late as it was.
        fn without_a_gap(ops: &[Op]) -> Result<(), TestCaseError> {
            let mut w = World::start();
            for op in ops {
                w.run(op);
            }
            w.come_to_rest();
            prop_assert_eq!(w.feed.cards(), &w.want()[..]);
            Ok(())
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(2048))]

            /// Whatever the order of changes, late writes, gaps, pages and switches: once the socket is back, the store has caught
            /// up, the repeat has run, the waits are over and every page is read, the list is what the server would show, as it is
            /// now, without a reload.
            #[test]
            fn in_every_order_the_list_ends_as_the_server_would_show_it(
                ops in proptest::collection::vec(op(), 0..60),
            ) {
                with_a_gap_at_the_end(&ops)?;
            }

            /// While the socket is up, no late answer hides an event or brings one back.
            #[test]
            fn without_a_gap_the_list_is_right_although_every_answer_can_be_late(
                ops in proptest::collection::vec(op_without_a_gap(), 0..60),
            ) {
                without_a_gap(&ops)?;
            }
        }

        /// The orders that made the first drafts of the list fail, as the property test found them.
        #[test]
        fn the_orders_that_failed_once() {
            let switch = [Op::Switch, Op::Read, Op::Deliver];
            let five_switches = switch.iter().cycle().take(15).cloned();
            let mut first = switch.to_vec();
            first.push(Op::Open(false));
            first.extend(five_switches);
            first.extend([Op::Open(true), Op::Judge(1, 0)]);
            let mut second = vec![Op::Open(false), Op::Open(true)];
            second.extend(switch.clone());
            second.push(Op::Judge(1, 0));
            let third = vec![
                Op::Open(false),
                Op::Open(false),
                Op::Open(true),
                Op::Open(false),
                Op::Close(2),
                Op::Write,
                Op::Resync,
            ];
            let fourth = vec![
                Op::Open(false),
                Op::Open(true),
                Op::Judge(1, 0),
                Op::Judge(1, 1),
            ];
            for ops in [first, second, third, fourth] {
                with_a_gap_at_the_end(&ops).expect("the list of the server");
            }
        }
    }
}
