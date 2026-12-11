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
    // A filter change drops a deferred requery and the base it would have saved.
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
