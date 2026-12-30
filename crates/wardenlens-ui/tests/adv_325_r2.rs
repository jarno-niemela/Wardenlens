//! Adversary round 2 for #325: the held-close and known-open logic of `recent::Feed` across filter changes (`clear`),
//! first pages that race the socket, socket drops and reconnects. Public API only; synthetic values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use serde_json::json;
use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::event_stream::{Session, Step};
use wardenlens_ui::recent::{
    Feed, Filter, MAX_CARDS, MAX_HELD, MAX_PAGES, PAGE_LIMIT, Query, Range,
};

/// 2026-01-15T12:00:00Z.
const NOON: i64 = 1_768_478_400_000;
const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;

fn ev(id: u64, camera: &str, start: i64, end: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: camera.to_owned(),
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
}

impl Server {
    fn page(&self, q: &Query, cursor: Option<&str>) -> EventList {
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

    fn open(&self) -> Vec<EventDto> {
        self.rows
            .values()
            .filter(|e| e.ended_at.is_none())
            .cloned()
            .collect()
    }
}

fn snapshot(session: &mut Session, seq: u64, open: &[EventDto]) -> Step {
    let chunks: Vec<&[EventDto]> = if open.is_empty() {
        vec![&[]]
    } else {
        open.chunks(10).collect()
    };
    let last = chunks.len() - 1;
    let mut step = Step::Nothing;
    for (i, c) in chunks.into_iter().enumerate() {
        let msg =
            json!({"v":1,"type":"snapshot","seq":seq,"events":c,"more":i != last}).to_string();
        step = session.on_text(&msg);
    }
    step
}

const HELLO: &str = r#"{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}"#;

/// NOTE: models the pre-#603 page (always the hour lookback via `requery_from(Some(..))`, the older cut/failure order); `adv_603_r1` and `adv_325_r5` model the current one.
fn requery(feed: &mut Feed, server: &Server, q: &Query, now: i64) {
    let newest = feed.take_requery_base().or(q.from_ms).unwrap_or(now - DAY);
    if let Some(r) = q.requery_from(Some(newest), now) {
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = server.page(&r, cursor.as_deref());
            let next = page.next_cursor.clone();
            feed.merge(page.events);
            match next {
                Some(n) => cursor = Some(n),
                None => break,
            }
        }
        // MODEL ADAPTED (r3): the page marks the list cut when the cap ends the loop with a cursor left.
        if cursor.is_some() {
            feed.mark_cut();
        }
    }
}

// ---- held close: survives a clear, is applied to the new load, never reopens ----

/// A close held for an event below the oldest card survives a filter change, and the new load's first page, read before
/// the close, does not show the event ongoing.
#[test]
fn a_held_close_survives_a_filter_change_and_closes_the_new_first_page() {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![ev(9, "cam-1", NOON - MIN, Some(NOON - MIN + 1))],
        next_cursor: Some("x".to_owned()),
    });
    // Event 3 is older than the only card and pages remain: held, not shown.
    let closed = ev(3, "cam-1", NOON - 30 * MIN, Some(NOON - 10));
    assert!(!feed.apply_live(&q, closed.clone()));
    assert!(feed.cards().iter().all(|c| c.id != 3));
    // The filter changes; the new load's first page was read while 3 was still open.
    feed.clear();
    feed.first_page(EventList {
        events: vec![ev(3, "cam-1", NOON - 30 * MIN, None)],
        next_cursor: None,
    });
    assert_eq!(feed.cards()[0].ended_at, closed.ended_at);
}

/// At most `MAX_HELD` closes are held: the oldest goes, the newest stays, and the list never grows from held closes alone.
#[test]
fn held_closes_are_bounded_and_the_newest_are_kept() {
    let q = Query::new(&Filter::default().with_range(Range::Last7d), NOON).expect("query");
    let mut feed = Feed::default();
    feed.first_page(EventList {
        events: vec![ev(1_000_000, "cam-1", NOON, None)],
        next_cursor: Some("x".to_owned()),
    });
    let n = MAX_HELD + 10;
    for i in 0..n {
        let id = u64::try_from(i).expect("id") + 1;
        let start = NOON - DAY + i64::try_from(i).expect("i") * 1_000;
        assert!(!feed.apply_live(&q, ev(id, "cam-1", start, Some(start + 500))));
    }
    assert_eq!(feed.cards().len(), 1, "held closes are not cards");
    // A page brings every one of them open: the newest MAX_HELD are closed by what was held, the oldest ten are not.
    let page: Vec<EventDto> = (0..n)
        .map(|i| {
            let id = u64::try_from(i).expect("id") + 1;
            ev(
                id,
                "cam-1",
                NOON - DAY + i64::try_from(i).expect("i") * 1_000,
                None,
            )
        })
        .collect();
    feed.append(EventList {
        events: page,
        next_cursor: None,
    });
    let closed = feed.cards().iter().filter(|c| c.ended_at.is_some()).count();
    assert_eq!(closed, MAX_HELD);
}

/// A stale snapshot or first page never turns a closed card open, whatever the known-open set says.
#[test]
fn known_open_never_reopens_a_closed_card() {
    let q = Query::new(&Filter::default(), NOON).expect("query");
    let mut feed = Feed::default();
    let _ = feed.apply_snapshot(&q, vec![ev(5, "cam-1", NOON - MIN, None)], false);
    assert!(feed.apply_live(&q, ev(5, "cam-1", NOON - MIN, Some(NOON))));
    // A first page read before the close, and a stale snapshot that still lists it open.
    feed.first_page(EventList {
        events: vec![ev(5, "cam-1", NOON - MIN, None)],
        next_cursor: None,
    });
    let _ = feed.apply_snapshot(&q, vec![ev(5, "cam-1", NOON - MIN, None)], false);
    assert_eq!(feed.cards()[0].ended_at, Some(NOON));
    assert!(!feed.open_unconfirmed());
}

// ---- multi-tick: filter changes, racing first pages, socket drops and reconnects ----

#[derive(Debug, Clone)]
enum Op {
    /// A new event opens now on this camera (0 or 1), `lag` ms ago.
    Open(u8, i64),
    /// The open event at this position closes now.
    Close(usize),
    /// The filter changes: the list is cleared and a first page is read now; its answer arrives after the next op.
    Filter(u8),
    /// The next page, read now, delivered at once.
    More,
    /// The socket drops: messages until the reconnect are lost.
    Drop,
    /// The socket reconnects: hello, snapshot, and a requery if asked.
    Reconnect,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0u8..2, 0i64..(2 * MIN)).prop_map(|(c, l)| Op::Open(c, l)),
        4 => (0usize..64).prop_map(Op::Close),
        2 => (0u8..3).prop_map(Op::Filter),
        2 => Just(Op::More),
        1 => Just(Op::Drop),
        1 => Just(Op::Reconnect),
    ]
}

fn filter_of(n: u8) -> Filter {
    let f = Filter::default().with_range(Range::Last7d);
    match n {
        0 => f,
        1 => f.with_camera(Some("cam-1")),
        _ => f.with_camera(Some("cam-2")),
    }
}

struct Page {
    feed: Feed,
    session: Session,
    connected: bool,
    query: Query,
    /// The first page read and not yet answered.
    pending_first: Option<EventList>,
}

impl Page {
    fn deliver(&mut self, server: &Server, now: i64) {
        if let Some(list) = self.pending_first.take() {
            self.feed.first_page(list);
            if self.feed.open_unconfirmed() {
                requery(&mut self.feed, server, &self.query, now);
            }
        }
    }

    fn message(&mut self, server: &Server, text: &str, now: i64) {
        if !self.connected {
            return;
        }
        match self.session.on_text(text) {
            Step::Event(e) => {
                self.feed.apply_live(&self.query, e);
            }
            Step::Snapshot { open, requery: r } => {
                let stale = self.feed.apply_snapshot(&self.query, open, r);
                if r || stale {
                    requery(&mut self.feed, server, &self.query, now);
                }
            }
            Step::Nothing => {}
        }
    }

    fn reconnect(&mut self, server: &Server, seq: u64, now: i64) {
        self.connected = true;
        self.session.on_connect();
        self.message(server, HELLO, now);
        let open = server.open();
        if let Step::Snapshot { open, requery: r } = snapshot(&mut self.session, seq, &open) {
            let stale = self.feed.apply_snapshot(&self.query, open, r);
            if r || stale {
                requery(&mut self.feed, server, &self.query, now);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(384))]

    /// Whatever the order of filter changes, first-page answers, live messages, drops and reconnects, once nothing is in
    /// flight and the socket is back, no card is ongoing that the server has closed, and the list keeps its bounds.
    #[test]
    fn no_card_stays_ongoing_across_filter_changes_and_reconnects(
        history in 0usize..200,
        open_every in 2usize..9,
        ops in proptest::collection::vec(op_strategy(), 0..90),
    ) {
        let mut server = Server::default();
        let mut now = NOON;
        for i in 0..history {
            let id = u64::try_from(i).expect("id") + 1;
            let start = NOON - i64::try_from(i).expect("i") * 9_000;
            let cam = if i % 3 == 0 { "cam-2" } else { "cam-1" };
            let end = (i % open_every != 0 || NOON - start > 50 * MIN).then_some(start + 2_000);
            server.rows.insert(id, ev(id, cam, start, end));
        }
        let mut next_id = u64::try_from(history).expect("n") + 1;
        let mut seq = 0u64;
        let query = Query::new(&filter_of(0), NOON).expect("query");
        let mut page = Page {
            feed: Feed::default(),
            session: Session::new(),
            connected: false,
            query,
            pending_first: None,
        };
        page.reconnect(&server, seq, now);
        page.pending_first = Some(server.page(&page.query, None));
        for op in &ops {
            let pending = page.pending_first.is_some();
            match op {
                Op::Open(c, lag) => {
                    now += 1_000;
                    let cam = if *c == 0 { "cam-1" } else { "cam-2" };
                    let e = ev(next_id, cam, now - lag, None);
                    next_id += 1;
                    server.rows.insert(e.id, e.clone());
                    seq += 1;
                    let msg = json!({"v":1,"type":"event","seq":seq,"change":"opened","event":e}).to_string();
                    page.message(&server, &msg, now);
                }
                Op::Close(k) => {
                    let open: Vec<u64> = server.open().iter().map(|e| e.id).collect();
                    if !open.is_empty() {
                        now += 1_000;
                        let id = open[k % open.len()];
                        let mut e = server.rows[&id].clone();
                        e.ended_at = Some(now.max(e.started_at));
                        e.end_reason = Some("stopped".to_owned());
                        server.rows.insert(id, e.clone());
                        seq += 1;
                        let msg = json!({"v":1,"type":"event","seq":seq,"change":"closed","event":e}).to_string();
                        page.message(&server, &msg, now);
                    }
                }
                Op::Filter(n) => {
                    // A newer load replaces any answer still in flight (the older one is dropped by its number).
                    page.feed.clear();
                    page.query = Query::new(&filter_of(*n), now).expect("query");
                    page.pending_first = Some(server.page(&page.query, None));
                    continue;
                }
                Op::More => {
                    if !pending && page.feed.can_load_more() {
                        let c = page.feed.next().expect("next").to_owned();
                        let list = server.page(&page.query, Some(&c));
                        if page.feed.is_next_cursor(&c) {
                            page.feed.append(list);
                        }
                    }
                }
                Op::Drop => page.connected = false,
                Op::Reconnect => {
                    if !page.connected {
                        page.reconnect(&server, seq, now);
                    }
                }
            }
            if pending {
                page.deliver(&server, now);
            }
            let shown: Vec<u64> = page.feed.cards().iter().map(|c| c.id).collect();
            let unique: BTreeSet<u64> = shown.iter().copied().collect();
            prop_assert_eq!(unique.len(), shown.len(), "an id twice: {:?}", shown);
            prop_assert!(shown.len() <= MAX_CARDS);
            prop_assert!(page.feed.pages() <= MAX_PAGES);
        }
        // Settle: the answer in flight arrives, the socket comes back.
        page.deliver(&server, now);
        if !page.connected {
            page.reconnect(&server, seq, now);
        }
        for c in page.feed.cards() {
            let truth = &server.rows[&c.id];
            prop_assert!(
                !(c.ended_at.is_none() && truth.ended_at.is_some()),
                "card {} shows ongoing, the server closed it at {:?}; query {:?}",
                c.id, truth.ended_at, page.query
            );
            prop_assert!(
                page.query.camera.as_ref().is_none_or(|cam| *cam == c.camera),
                "card {} of {} under the filter {:?}", c.id, c.camera, page.query.camera
            );
        }
    }
}

// ---- the requery's page cap: a gap it cannot fill must be said, not left as a silent hole ----

/// The page's `run_requery` (`recent_page.rs`) merges at most `MAX_PAGES` pages and stops. When a socket gap held more
/// events than that, the oldest of them are neither listed nor reachable by "Load more" (the load's cursor belongs to a
/// query that ends at the load's time), and the list sits between two cards that are not adjacent on the server. Modelled
/// here with the same loop the page runs; either every server event between the oldest and the newest card is listed, or
/// the list says it is cut.
#[test]
fn a_requery_that_hits_its_page_cap_leaves_no_silent_hole() {
    let mut server = Server::default();
    // Twenty events before the load, all closed.
    for i in 0..20u64 {
        let start = NOON - i64::try_from(i).expect("i") * 10_000;
        server
            .rows
            .insert(i + 1, ev(i + 1, "cam-1", start, Some(start + 1_000)));
    }
    let q = Query::new(&Filter::default(), NOON + 1).expect("query");
    let mut feed = Feed::default();
    feed.first_page(server.page(&q, None));
    assert_eq!(feed.cards().len(), 20);
    // The socket is away for ten minutes; 600 short events open and close in that time.
    let gap = 600u64;
    for i in 0..gap {
        let start = NOON + 1_000 + i64::try_from(i).expect("i") * 1_000;
        server
            .rows
            .insert(100 + i, ev(100 + i, "cam-1", start, Some(start + 500)));
    }
    let now = NOON + 1_000 + i64::try_from(gap).expect("gap") * 1_000 + 1_000;
    // The reconnect's snapshot asks for a requery; the page runs it.
    requery(&mut feed, &server, &q, now);
    let shown: BTreeSet<u64> = feed.cards().iter().map(|c| c.id).collect();
    let oldest = feed.cards().last().expect("cards");
    let newest = feed.cards().first().expect("cards");
    let missing: Vec<u64> = server
        .rows
        .values()
        .filter(|e| {
            (e.started_at, e.id) > (oldest.started_at, oldest.id)
                && (e.started_at, e.id) < (newest.started_at, newest.id)
                && !shown.contains(&e.id)
        })
        .map(|e| e.id)
        .collect();
    assert!(
        missing.is_empty() || feed.is_cut(),
        "{} events between the newest and oldest card are missing and the list is not cut (first missing {:?})",
        missing.len(),
        missing.first()
    );
}

/// `matches_live` deliberately has no upper bound because "the server's clock and the browser's differ". The requery of a
/// kind filter, which exists to bring what a socket gap missed, bounds `to` at the browser's `now`: an event the server
/// dates a few seconds ahead of the browser, opened and closed during the gap, is excluded by `started_at < to` and never
/// shown.
#[test]
fn a_kind_requery_reaches_an_event_dated_a_little_ahead_of_the_browser() {
    let f = Filter::default().with_kind(Some("motion"));
    let q = Query::new(&f, NOON).expect("query");
    let browser_now = NOON + 10 * MIN;
    // The server's clock is five seconds ahead; it opened and closed this event two seconds "after" the browser's now.
    let ahead = ev(7, "cam-1", browser_now + 2_000, Some(browser_now + 3_000));
    let r = q
        .requery_from(Some(NOON - MIN), browser_now)
        .expect("requery");
    let reaches = r.to_ms.is_none_or(|to| ahead.started_at < to)
        && r.from_ms
            .is_none_or(|from| ahead.ended_at.is_none_or(|end| end >= from));
    assert!(
        reaches,
        "requery {r:?} excludes an event 2 s ahead of the browser"
    );
}
