//! Adversary round 1 for #603 (PR #621 at 0d478a1), kept and updated to the page's round-2 logic: the Recent page's requery
//! after the late-first-snapshot, filter-change and failed-requery fixes. Public API only; synthetic values; no network, no
//! clock. Where a test needs the page, it copies the page's decision (`recent_page.rs`): `on_step` runs `run_requery` only
//! when `apply_snapshot` says so (the feed alone decides), `finish_first` when `open_unconfirmed() ||
//! take_deferred_requery()`, and `run_requery` reads `requery_lookback()` before `take_requery_base()`, builds
//! `requery_for(base, lookback, now)`, and marks the list cut when no request can be written.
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
use wardenlens_ui::recent::{
    Feed, Filter, MAX_PAGES, PAGE_LIMIT, Query, Range, RequeryEnd, requery_end,
};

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

/// A keyset-cursor store honouring camera, kind, from (ended at or after, or open) and to (started before), as #313.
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
            .filter(|e| matches(q, e))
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

    fn open(&self) -> Vec<EventDto> {
        self.rows
            .values()
            .filter(|e| e.ended_at.is_none())
            .cloned()
            .collect()
    }
}

fn matches(q: &Query, e: &EventDto) -> bool {
    q.camera.as_ref().is_none_or(|c| *c == e.camera)
        && q.kind.as_ref().is_none_or(|k| *k == e.kind)
        && q.from_ms
            .is_none_or(|f| e.ended_at.is_none_or(|end| end >= f))
        && q.to_ms.is_none_or(|t| e.started_at < t)
}

fn listed(feed: &Feed, id: u64) -> bool {
    feed.cards().iter().any(|c| c.id == id)
}

/// A model of `run_requery` (`recent_page.rs`), run to its end in one go (same generation). Returns whether a request was made at all.
fn run_requery(feed: &mut Feed, server: &mut Server, q: &Query, now: i64) -> bool {
    let lookback = feed.requery_lookback();
    let saved_base = feed.take_requery_base();
    let Some(r) = q.requery_for(saved_base, lookback, now) else {
        // The page: no request can be written, so the list is cut (never silently nothing).
        feed.mark_cut();
        return false;
    };
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let page = server.page(&r, cursor.take().as_deref());
        let next = page.next_cursor.clone();
        feed.merge(page.events);
        match next {
            Some(n) => cursor = Some(n),
            None => break,
        }
    }
    match requery_end(cursor.is_some(), false, true) {
        RequeryEnd::Nothing => feed.requery_complete(),
        RequeryEnd::MarkCut => feed.mark_cut(),
        RequeryEnd::MarkCutAndRestoreBase => feed.mark_requery_failed(saved_base),
    }
    true
}

/// A model of `on_step`'s snapshot arm: the feed alone decides whether a requery runs.
fn on_snapshot(feed: &mut Feed, server: &mut Server, q: &Query, requery: bool, now: i64) {
    let open = server.open();
    if feed.apply_snapshot(q, open, requery) {
        let _ = run_requery(feed, server, q, now);
    }
}

/// A model of `finish_first`.
fn finish_first(feed: &mut Feed, server: &mut Server, q: &Query, list: EventList, now: i64) {
    feed.first_page(list);
    let deferred = feed.take_deferred_requery();
    if feed.open_unconfirmed() || deferred {
        let _ = run_requery(feed, server, q, now);
    }
}

/// 700 closed events over the last day, one every two minutes (as `adv_325_r3`'s busy camera).
fn busy_day(server: &mut Server) {
    for i in 0..700i64 {
        let s = NOON - DAY + 10 + i * 2 * MIN;
        let id = u64::try_from(i).expect("id") + 1;
        server.rows.insert(id, ev(id, s, Some(s + 1_000)));
    }
}

// ---- AC "snapshot during a filter change": defer the requery until finish_first ----------------------------------------

/// The ticket: a reconnect snapshot arriving between `clear()` and the first page "races the first page, which can produce
/// a false cut. Defer the requery until `finish_first`." Guards against the page running a requery at once because the step
/// says `requery: true`: that requery would find an empty list and no pending base, count from the filter's start, read the
/// whole day newest-first on a busy camera, hit the page cap and cut the list on load (the r3 standard: `a_first_page_after_the_snapshot_requeries_from_its_unconfirmed_card_not_the_filter_start`).
#[test]
fn a_reconnect_snapshot_during_a_filter_change_does_not_cut_a_busy_list_on_load() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    busy_day(&mut server);
    let mut feed = Feed::default();
    // The page's first load, socket synced (snapshot before the page, the deferred requery after it).
    on_snapshot(&mut feed, &mut server, &q, false, NOON);
    let first = server.page(&q, None);
    finish_first(&mut feed, &mut server, &q, first, NOON);
    assert!(!feed.is_cut(), "the first load itself is not cut");
    // The socket drops; the user changes the filter (same filter, a new load) while it is away.
    let q2 = Query::new(&Filter::default().with_range(Range::Last24h), NOON + MIN).expect("query");
    feed.clear();
    let first2 = server.page(&q2, None);
    // The reconnect's snapshot completes before the new first page arrives.
    server.requests = 0;
    on_snapshot(&mut feed, &mut server, &q2, true, NOON + MIN);
    let early = server.requests;
    finish_first(&mut feed, &mut server, &q2, first2, NOON + MIN);
    assert!(
        !feed.is_cut(),
        "a reconnect during a filter change cut the busy list on load: the requery ran before the first page ({early} \
         requests from the filter's start), not deferred to finish_first"
    );
    assert_eq!(early, 0, "the requery waits for the first page");
}

// ---- the extra request per load ---------------------------------------------------------------------------------------

/// The PR: "every first load now makes one short extra listing request, from the newest event". Guards against the
/// first-snapshot requery reading an hour before the newest card: on a camera with an event a minute (common for motion) that
/// would be two more pages that the first page already holds or that are page two's, merged into the list on load.
#[test]
fn the_first_snapshot_requery_on_a_one_a_minute_camera_is_one_request() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    for i in 0..(24 * 60) {
        let s = NOON - DAY + 10 + i * MIN;
        let id = u64::try_from(i).expect("id") + 1;
        server.rows.insert(id, ev(id, s, Some(s + 1_000)));
    }
    let mut feed = Feed::default();
    on_snapshot(&mut feed, &mut server, &q, false, NOON);
    let first = server.page(&q, None);
    server.requests = 0;
    finish_first(&mut feed, &mut server, &q, first, NOON);
    assert_eq!(
        server.requests,
        1,
        "one short extra request per load; the list now shows {} cards from page one",
        feed.cards().len()
    );
}

/// The same with more than a page cap of events in the hour before the newest card (several busy cameras on "all
/// cameras"): an hour's lookback would cut the first load at once and turn infinite scroll off after page one, although
/// nothing was missed. The e2e `paged_world` keeps its 1 s spacing to exercise this.
#[test]
fn the_first_load_of_a_busy_list_is_not_cut_by_the_first_snapshot_requery() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    for i in 0..1_200i64 {
        let s = NOON - HOUR + 10 + i * 3_000;
        let id = u64::try_from(i).expect("id") + 1;
        server.rows.insert(id, ev(id, s, Some(s + 1_000)));
    }
    let mut feed = Feed::default();
    on_snapshot(&mut feed, &mut server, &q, false, NOON);
    let first = server.page(&q, None);
    server.requests = 0;
    finish_first(&mut feed, &mut server, &q, first, NOON);
    assert!(
        !feed.is_cut() && feed.can_load_more(),
        "cut on load after {} requery requests ({} cards, page {})",
        server.requests,
        feed.cards().len(),
        feed.pages()
    );
}

// ---- the r3/r4 kept tests, with the first snapshot after the first page as it is on the page --------------------------

/// `adv_325_r3::a_snapshot_that_needs_no_requery_leaves_no_base_for_a_requery_hours_later` without `synced_feed`: the late
/// first snapshot now requeries (and so takes its base at once); the reconnect hours later must still count from the
/// newest card before it, not cut the list.
#[test]
fn a_late_first_snapshot_s_requery_leaves_no_base_for_a_reconnect_hours_later() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    for i in 0..60u64 {
        let s = NOON - DAY + 1 + i64::try_from(i).expect("i") * 20 * MIN;
        server.rows.insert(i + 1, ev(i + 1, s, Some(s + MIN)));
    }
    let mut feed = Feed::default();
    let first = server.page(&q, None);
    finish_first(&mut feed, &mut server, &q, first, NOON);
    on_snapshot(&mut feed, &mut server, &q, false, NOON);
    assert!(!feed.is_cut());
    for (id, i) in (10_000u64..).zip(0..520i64) {
        let s = NOON + 1 + i * 55_000;
        let e = ev(id, s, Some(s + 1_000));
        server.rows.insert(id, e.clone());
        feed.apply_live(&q, e);
    }
    let newest_before_gap = feed.newest_started().expect("cards");
    let now = newest_before_gap + MIN;
    server.requests = 0;
    on_snapshot(&mut feed, &mut server, &q, true, now);
    assert!(
        !feed.is_cut(),
        "a reconnect that missed nothing cut the list after {} requests",
        server.requests
    );
}

/// `adv_325_r3::the_reconnect_base_is_the_newest_card_before_the_reconnect_snapshot` with the late first snapshot's
/// requery taken, as the page takes it.
#[test]
fn after_a_late_first_snapshot_the_reconnect_base_is_the_newest_card_before_the_reconnect() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![ev(1, NOON - HOUR, Some(NOON - HOUR + MIN))],
        next_cursor: None,
    });
    assert!(
        feed.apply_snapshot(&q, vec![], false),
        "the late first snapshot requeries"
    );
    assert_eq!(
        feed.take_requery_base(),
        Some(NOON - HOUR),
        "from the page's newest card"
    );
    let later = NOON + 8 * HOUR;
    feed.apply_live(&q, ev(2, later, Some(later + MIN)));
    let _ = feed.apply_snapshot(&q, vec![], true);
    assert_eq!(feed.take_requery_base(), Some(later));
}

/// `adv_325_r4`'s empty-list gap without `synced_feed`: an empty first page, the late first snapshot (its requery from the
/// filter's start finds nothing), then three hours away; A opens and closes early in the gap, Y is open at the reconnect.
#[test]
fn after_a_late_first_snapshot_over_an_empty_list_a_reconnect_lists_the_gap() {
    for range in [Range::LastHour, Range::Last24h, Range::Last7d, Range::Any] {
        let q = Query::new(
            &Filter::default()
                .with_range(range)
                .with_camera(Some("cam-1")),
            NOON,
        )
        .expect("query");
        let mut server = Server::default();
        let mut feed = Feed::default();
        let first = server.page(&q, None);
        finish_first(&mut feed, &mut server, &q, first, NOON);
        on_snapshot(&mut feed, &mut server, &q, false, NOON);
        assert_eq!(feed.cards(), []);
        let a = ev(1, NOON + 5 * MIN, Some(NOON + 6 * MIN));
        let y = ev(2, NOON + 3 * HOUR - MIN, None);
        server.rows.insert(1, a);
        server.rows.insert(2, y);
        on_snapshot(&mut feed, &mut server, &q, true, NOON + 3 * HOUR);
        assert!(
            (listed(&feed, 1) && listed(&feed, 2)) || feed.is_cut(),
            "{range:?}: {:?}",
            feed.cards().iter().map(|c| c.id).collect::<Vec<_>>()
        );
    }
}

// ---- other orders -----------------------------------------------------------------------------------------------------

/// The first page fails while the first snapshot ever waits for it (`WaitingDeferred`); the retry is a new load. Its page is
/// read after the snapshot, and the socket delivers everything after it: an event that opens and closes between the
/// snapshot and the retry is listed.
#[test]
fn a_retry_after_a_failed_first_page_lists_what_happened_since_the_first_snapshot() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    let mut feed = Feed::default();
    on_snapshot(&mut feed, &mut server, &q, false, NOON);
    // The first page fails: `finish_first` leaves the feed alone. A opens and closes, delivered live.
    let a = ev(1, NOON + MIN, None);
    server.rows.insert(1, a.clone());
    feed.apply_live(&q, a);
    let closed = ev(1, NOON + MIN, Some(NOON + 2 * MIN));
    server.rows.insert(1, closed.clone());
    feed.apply_live(&q, closed);
    // Retry: a new load.
    let q2 = Query::new(
        &Filter::default().with_range(Range::Last24h),
        NOON + 3 * MIN,
    )
    .expect("query");
    feed.clear();
    let first = server.page(&q2, None);
    finish_first(&mut feed, &mut server, &q2, first, NOON + 3 * MIN);
    assert!(listed(&feed, 1) || feed.is_cut());
    assert_eq!(
        feed.cards()
            .iter()
            .find(|c| c.id == 1)
            .and_then(|c| c.ended_at),
        Some(NOON + 2 * MIN)
    );
}

/// A failed requery cuts the list; the next reconnect's requery counts from the failed base and lifts it. A cap's cut, set
/// in between, stays.
#[test]
fn a_complete_requery_lifts_only_the_failure_s_cut_not_the_cap_s() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![ev(1, NOON - HOUR, Some(NOON - HOUR + MIN))],
        next_cursor: None,
    });
    let _ = feed.apply_snapshot(&q, vec![], false);
    let base = feed.take_requery_base();
    feed.mark_requery_failed(base);
    assert!(feed.is_cut());
    feed.mark_cut();
    assert_eq!(
        feed.take_requery_base(),
        base,
        "the failed base is pending again"
    );
    feed.requery_complete();
    assert!(feed.is_cut(), "the cap's cut stays");
}

/// A failed requery's cut must not hide paging: infinite scroll goes on while only the failure (not a cap) cut the list.
#[test]
fn a_failed_requery_does_not_stop_infinite_scroll() {
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![ev(1, NOON - HOUR, Some(NOON - HOUR + MIN))],
        next_cursor: Some("x".to_owned()),
    });
    feed.mark_requery_failed(Some(NOON - HOUR));
    assert!(feed.is_cut());
    assert!(
        feed.can_load_more(),
        "the older pages are still there to read"
    );
}

// ---- requery_from: never silently nothing -----------------------------------------------------------------------------

/// "Any time" lists events with any stored time. A newest card whose start cannot be written as a date (a camera clock in
/// 2100, or 1999) must not make `requery_from` return `None` so that `run_requery` ends with no request and no cut: an event
/// that opened and closed while the socket was away would be silently missing.
#[test]
fn an_any_time_requery_from_an_unwritable_base_still_reads_the_gap() {
    let q = Query::new(&Filter::default().with_range(Range::Any), NOON).expect("query");
    let far = 4_102_444_800_000 + DAY; // 2100-01-02
    let mut server = Server::default();
    server.rows.insert(1, ev(1, far, Some(far + MIN)));
    let mut feed = Feed::default();
    on_snapshot(&mut feed, &mut server, &q, false, NOON);
    let first = server.page(&q, None);
    finish_first(&mut feed, &mut server, &q, first, NOON);
    assert!(listed(&feed, 1));
    // Away; A opens and closes; the reconnect.
    server
        .rows
        .insert(2, ev(2, NOON + HOUR, Some(NOON + HOUR + MIN)));
    on_snapshot(&mut feed, &mut server, &q, true, NOON + 2 * HOUR);
    assert!(
        listed(&feed, 2) || feed.is_cut(),
        "A is missing and the list is not cut: requery_from({far}) = {:?}",
        q.requery_for(Some(far), true, NOON + 2 * HOUR)
    );
}

/// A kind needs both bounds at most seven days apart, so a kind requery after a socket away for more than a week starts
/// at `now - 7 d`: an event early in the gap (inside the load's range) is not read, and the list is not cut.
#[test]
#[ignore = "pre-existing: kind requery clamps from to now-7d after a >7 d absence; #622"]
fn a_kind_requery_after_more_than_a_week_away_lists_the_gap_or_is_cut() {
    let filter = Filter::default()
        .with_range(Range::Last7d)
        .with_kind(Some("motion"));
    let q = Query::new(&filter, NOON).expect("query");
    let mut server = Server::default();
    let mut feed = Feed::default();
    on_snapshot(&mut feed, &mut server, &q, false, NOON);
    let first = server.page(&q, None);
    finish_first(&mut feed, &mut server, &q, first, NOON);
    feed.apply_live(&q, ev(1, NOON + MIN, Some(NOON + 2 * MIN)));
    server
        .rows
        .insert(1, ev(1, NOON + MIN, Some(NOON + 2 * MIN)));
    // Away for eight days; A happens on day one of the gap.
    server
        .rows
        .insert(2, ev(2, NOON + HOUR, Some(NOON + HOUR + MIN)));
    let now = NOON + 8 * DAY;
    on_snapshot(&mut feed, &mut server, &q, true, now);
    assert!(
        listed(&feed, 2) || feed.is_cut(),
        "A ({} h into the gap, in the load's range) is missing and the list is not cut",
        1
    );
}
