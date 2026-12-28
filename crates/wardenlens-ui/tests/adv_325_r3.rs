//! Adversary round 3 for #325: the requery base a snapshot saves (`Feed::take_requery_base`) and the cut a requery marks
//! at its page cap. Public API only; synthetic values; no network, no clock. The page's `run_requery` loop is modelled as
//! in `adv_325_r2.rs`.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::BTreeMap;

use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::recent::{Feed, Filter, MAX_PAGES, PAGE_LIMIT, Query, Range};

/// 2026-01-15T12:00:00Z.
const NOON: i64 = 1_768_478_400_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;

fn ev(id: u64, start: i64, end: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: "cam-1".to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: start,
        ended_at: end,
        end_reason: end.map(|_| "stopped".to_owned()),
        truncated: false,
        verdict: None,
        filter_reason: None,
    }
}

/// A keyset-cursor store that honours camera, kind, from and to as #313's route does.
#[derive(Default)]
struct Server {
    rows: BTreeMap<u64, EventDto>,
    requests: usize,
}

impl Server {
    fn page(&mut self, q: &Query, cursor: Option<&str>) -> EventList {
        self.requests += 1;
        let after: Option<(i64, u64)> = cursor.map(|c| {
            let (s, i) = c.split_once(':').expect("cursor");
            (s.parse().expect("start"), i.parse().expect("id"))
        });
        let mut all: Vec<EventDto> = self
            .rows
            .values()
            .filter(|e| {
                q.camera.as_ref().is_none_or(|c| *c == e.camera)
                    && q.kind.as_ref().is_none_or(|k| *k == e.kind)
                    && q.from_ms
                        .is_none_or(|f| e.ended_at.is_none_or(|end| end >= f))
                    && q.to_ms.is_none_or(|t| e.started_at < t)
            })
            .filter(|e| after.is_none_or(|k| (e.started_at, e.id) < k))
            .cloned()
            .collect();
        all.sort_by_key(|e| std::cmp::Reverse((e.started_at, e.id)));
        let limit = usize::try_from(PAGE_LIMIT).expect("limit");
        let page: Vec<EventDto> = all.iter().take(limit).cloned().collect();
        let next = (all.len() > limit)
            .then(|| page.last().map(|l| format!("{}:{}", l.started_at, l.id)))
            .flatten();
        EventList {
            events: page,
            next_cursor: next,
        }
    }
}

/// `recent_page::run_requery` as of 1c2cd55: base from `take_requery_base`, else the filter's start, else a day back; at
/// most `MAX_PAGES` pages; cut when the loop ends with a cursor left.
/// NOTE: models the pre-#603 page (always the hour lookback via `requery_from(Some(..))`, the older cut/failure order); `adv_603_r1` and `adv_325_r5` model the current one.
fn requery(feed: &mut Feed, server: &mut Server, q: &Query, now: i64) {
    let newest = feed.take_requery_base().or(q.from_ms).unwrap_or(now - DAY);
    if let Some(r) = q.requery_from(Some(newest), now) {
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = server.page(&r, cursor.take().as_deref()); // MODEL GLUE (r4): the page takes the cursor, so a last page leaves none
            let next = page.next_cursor.clone();
            feed.merge(page.events);
            match next {
                Some(n) => cursor = Some(n),
                None => break,
            }
        }
        if cursor.is_some() {
            feed.mark_cut();
        }
    }
}

/// A snapshot that asks for no requery (the first of a connection, nothing omitted) still saves a base, and nothing takes
/// it until the next requery, hours later. That requery then counts from the page's load instead of from the newest card
/// before the gap: on a busy camera it reads the whole session newest-first, hits the page cap and cuts the list (infinite
/// scroll stops) although the socket missed nothing.
/// A feed that has applied a snapshot already (#603): the FIRST snapshot after a load's first page now asks for a requery
/// (the late first snapshot), so the tests below, about a LATER snapshot that needs none, start from a synced feed.
fn synced_feed(q: &Query) -> Feed {
    let mut feed = Feed::default();
    let _ = feed.apply_snapshot(q, vec![], false);
    feed.clear();
    feed
}

#[test]
fn a_snapshot_that_needs_no_requery_leaves_no_base_for_a_requery_hours_later() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    // The first page: 50 of 60 closed events of the last day, with an older page left on the server.
    for i in 0..60u64 {
        let s = NOON - DAY + 1 + i64::try_from(i).expect("i") * 20 * MIN;
        server.rows.insert(i + 1, ev(i + 1, s, Some(s + MIN)));
    }
    let mut feed = synced_feed(&q);
    let first = server.page(&q, None);
    assert!(first.next_cursor.is_some(), "older pages remain");
    feed.first_page(first);
    // The socket's first snapshot: nothing open, nothing omitted, no requery asked for (a first connection).
    let stale = feed.apply_snapshot(&q, vec![], false);
    assert!(!stale);
    // Eight hours of live events, each closed, all delivered by the socket.
    for (id, i) in (10_000u64..).zip(0..520i64) {
        let s = NOON + 1 + i * 55_000;
        let e = ev(id, s, Some(s + 1_000));
        server.rows.insert(id, e.clone());
        feed.apply_live(&q, e);
    }
    let newest_before_gap = feed.newest_started().expect("cards");
    // The socket drops and reconnects at once: nothing was missed. The reconnect's snapshot asks for a requery.
    let now = newest_before_gap + MIN;
    let _ = feed.apply_snapshot(&q, vec![], true);
    assert!(!feed.is_cut(), "not cut before the requery");
    server.requests = 0;
    requery(&mut feed, &mut server, &q, now);
    assert!(
        !feed.is_cut(),
        "a reconnect that missed nothing cut the list after {} requery requests (the base was the page load's, \
         {} h before the newest card)",
        server.requests,
        (newest_before_gap - NOON) / HOUR
    );
}

/// The base itself, without the model: the reconnect's base is the newest card before that snapshot, not the newest card
/// of a snapshot hours before that asked for no requery.
#[test]
fn the_reconnect_base_is_the_newest_card_before_the_reconnect_snapshot() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = synced_feed(&q);
    feed.first_page(EventList {
        events: vec![ev(1, NOON - HOUR, Some(NOON - HOUR + MIN))],
        next_cursor: None,
    });
    let _ = feed.apply_snapshot(&q, vec![], false);
    let later = NOON + 8 * HOUR;
    feed.apply_live(&q, ev(2, later, Some(later + MIN)));
    let _ = feed.apply_snapshot(&q, vec![], true);
    assert_eq!(feed.take_requery_base(), Some(later));
}

/// The page's own race: the socket's snapshot arrives before the first page (the list is empty, so the saved base is
/// "none"), then the first page shows an open card the snapshot omits and `finish_first` requeries. The saved "none" sends
/// the requery back to the filter's start (24 h) instead of the card's start: on a busy camera it cuts the list on load.
#[test]
fn a_first_page_after_the_snapshot_requeries_from_its_unconfirmed_card_not_the_filter_start() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    for i in 0..700i64 {
        let s = NOON - DAY + 10 + i * 2 * MIN;
        let id = u64::try_from(i).expect("id") + 1;
        server.rows.insert(id, ev(id, s, Some(s + 1_000)));
    }
    // X: opened 10 min ago, closed just before the snapshot; the first page was read while X was still open.
    let x_start = NOON - 10 * MIN;
    let mut feed = Feed::default();
    let _ = feed.apply_snapshot(&q, vec![], false);
    let mut first = server.page(&q, None);
    first.events.insert(0, ev(9_999, x_start, None));
    server
        .rows
        .insert(9_999, ev(9_999, x_start, Some(NOON - MIN)));
    feed.first_page(first);
    assert!(
        feed.open_unconfirmed(),
        "X is open and the socket says it is not"
    );
    server.requests = 0;
    requery(&mut feed, &mut server, &q, NOON);
    let x = feed
        .cards()
        .iter()
        .find(|c| c.id == 9_999)
        .expect("X listed");
    assert_eq!(x.ended_at, Some(NOON - MIN), "X's close fetched");
    assert!(
        !feed.is_cut(),
        "finish_first's requery read {} pages from the filter start and cut a list that missed nothing older",
        server.requests
    );
}
