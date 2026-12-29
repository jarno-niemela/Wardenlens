//! Adversary round 5 for #325: the pending requery base after e81c00b (`PendingBase`), attacked in every order of
//! snapshots, first pages, requery pages, failures and filter changes. Public API only; synthetic values; no network, no
//! clock. The page's `load_first`/`finish_first`/`on_step`/`run_requery`/`end_requery` (`recent_page.rs` after #603 round 2:
//! the feed alone decides when a snapshot requeries, the base carries its own lookback, an unwritable requery cuts) are
//! modelled as an explicit state machine so that each await point is an op the proptest can reorder.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::recent::{
    Feed, Filter, MAX_PAGES, PAGE_LIMIT, Query, Range, RequeryEnd, requery_end,
};

/// 2026-01-15T12:00:00Z.
const NOON: i64 = 1_768_478_400_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;

fn ev(id: u64, cam: &str, kind: &str, start: i64, end: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: cam.to_owned(),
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

/// A keyset-cursor store honouring camera, kind, from (ended at or after, or open) and to (started before), as #313.
#[derive(Default, Clone)]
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

/// `run_requery` as the page has it after #603 round 2, run to the end in one go.
fn requery_now(feed: &mut Feed, server: &Server, q: &Query, now: i64, fail_page: Option<usize>) {
    let lookback = feed.requery_lookback();
    let saved_base = feed.take_requery_base();
    let Some(r) = q.requery_for(saved_base, lookback, now) else {
        feed.mark_cut();
        return;
    };
    let mut cursor: Option<String> = None;
    let mut errored = false;
    for n in 0..MAX_PAGES {
        if fail_page == Some(n + 1) {
            errored = true;
            break;
        }
        let page = server.page(&r, cursor.take().as_deref());
        let next = page.next_cursor.clone();
        feed.merge(page.events);
        match next {
            Some(n) => cursor = Some(n),
            None => break,
        }
    }
    match requery_end(cursor.is_some(), errored, true) {
        RequeryEnd::Nothing => feed.requery_complete(),
        RequeryEnd::MarkCut => feed.mark_cut(),
        RequeryEnd::MarkCutAndRestoreBase => feed.mark_requery_failed(saved_base),
    }
}

// ---- table: "any time" over an empty list after a gap longer than the 24 h fallback ----

/// The Recent page left open on "any time" for a quiet camera (empty list), the laptop asleep for a weekend (48 h).
/// An event that opened and closed 30 h ago (inside the gap) matches the filter. After the reconnect's requery the list
/// must list it or say it is cut. e81c00b documents the empty-list base as "the filter's start", but for "any time" the
/// page substitutes a day back, so the requery counts from now - 25 h.
#[test]
fn a_reconnect_over_an_empty_any_time_list_after_a_weekend_gap_lists_the_gap_or_is_cut() {
    let filter = Filter::default()
        .with_range(Range::Any)
        .with_camera(Some("cam-1"));
    let q = Query::new(&filter, NOON).expect("query");
    let mut server = Server::default();
    let mut feed = Feed::default();
    feed.first_page(server.page(&q, None));
    assert_eq!(feed.cards(), []);
    let _ = feed.apply_snapshot(&q, vec![], false);
    // The socket drops; 48 h later it is back. A happened 18 h into the gap.
    let now = NOON + 48 * HOUR;
    let a = ev(
        1,
        "cam-1",
        "motion",
        NOON + 18 * HOUR,
        Some(NOON + 18 * HOUR + MIN),
    );
    server.rows.insert(a.id, a);
    let _ = feed.apply_snapshot(&q, server.open(), true);
    requery_now(&mut feed, &server, &q, now, None);
    assert!(
        listed(&feed, 1) || feed.is_cut(),
        "A (30 h ago, inside the gap, matches \"any time\") is missing and the list is not cut"
    );
}

/// The same with a failed requery first: the failure cuts the list (fine), but the retry after it must still reach the gap.
/// Pins that `FromFilterStart` restored after a failure keeps meaning the filter's start.
#[test]
fn a_failed_requery_over_an_empty_list_restores_the_filters_start() {
    let filter = Filter::default()
        .with_range(Range::Last24h)
        .with_camera(Some("cam-1"));
    let q = Query::new(&filter, NOON).expect("query");
    let mut server = Server::default();
    let mut feed = Feed::default();
    feed.first_page(server.page(&q, None));
    let _ = feed.apply_snapshot(&q, vec![], false);
    let a = ev(1, "cam-1", "motion", NOON + 10 * MIN, Some(NOON + 11 * MIN));
    let y = ev(2, "cam-1", "motion", NOON + 3 * HOUR, None);
    server.rows.insert(1, a);
    server.rows.insert(2, y);
    let _ = feed.apply_snapshot(&q, server.open(), true);
    requery_now(&mut feed, &server, &q, NOON + 3 * HOUR, Some(1));
    assert!(feed.is_cut());
    assert!(!listed(&feed, 1));
    // The next reconnect (the list is no longer empty: Y is listed) must still count from the filter's start.
    let _ = feed.apply_snapshot(&q, server.open(), true);
    assert_eq!(
        feed.take_requery_base(),
        None,
        "FromFilterStart survives a newer snapshot"
    );
}

/// A snapshot over an empty list that does NOT lead to a requery (first connection, nothing omitted) saves nothing: a later
/// requery from the first page's unconfirmed open card counts from that card, not from the filter's start.
#[test]
fn a_first_snapshot_over_an_empty_list_saves_no_base() {
    let q = Query::new(&Filter::default().with_range(Range::Last7d), NOON).expect("query");
    let mut feed = Feed::default();
    let _ = feed.apply_snapshot(&q, vec![], false);
    feed.first_page(EventList {
        events: vec![ev(5, "c", "motion", NOON - MIN, None)],
        next_cursor: None,
    });
    assert!(feed.open_unconfirmed());
    assert_eq!(feed.take_requery_base(), Some(NOON - MIN));
}

/// After a filter change (clear), a pending base of the old filter must not carry over.
#[test]
fn a_clear_drops_a_pending_from_filter_start() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut feed = Feed::default();
    let _ = feed.apply_snapshot(&q, vec![ev(1, "c", "motion", NOON, None)], true);
    feed.clear();
    feed.first_page(EventList {
        events: vec![ev(2, "c", "motion", NOON + HOUR, Some(NOON + HOUR + 1))],
        next_cursor: None,
    });
    assert_eq!(feed.take_requery_base(), Some(NOON + HOUR));
}

/// The first page is read at T0; the socket's first connection is refused (or slow) and its first snapshot completes at
/// T1 = T0 + 30 s (one backoff step later). An event that opened and closed between T0 and T1 is in neither the page nor
/// the snapshot nor any live message, and the first snapshot asks for no requery (`Session` requeries only after an
/// earlier connection synced). The list then shows "live" without it, and never says it is incomplete.
#[test]
fn an_event_between_the_first_page_and_a_late_first_snapshot_is_listed() {
    let q = Query::new(&Filter::default().with_range(Range::Last24h), NOON).expect("query");
    let mut server = Server::default();
    server.rows.insert(
        1,
        ev(1, "c", "motion", NOON - HOUR, Some(NOON - HOUR + MIN)),
    );
    let mut feed = Feed::default();
    let first = server.page(&q, None);
    // The socket is still connecting; A opens and closes.
    server
        .rows
        .insert(2, ev(2, "c", "motion", NOON + 5_000, Some(NOON + 15_000)));
    feed.first_page(first);
    let unconfirmed = feed.open_unconfirmed();
    // The first snapshot (requery: false, as `Session` says for a first connection).
    let stale = feed.apply_snapshot(&q, server.open(), false);
    if unconfirmed || stale {
        requery_now(&mut feed, &server, &q, NOON + 30_000, None);
    }
    assert!(
        listed(&feed, 2) || feed.is_cut(),
        "A (opened and closed while the first socket was connecting) is missing and the list is not cut: {:?}",
        feed.cards().iter().map(|c| c.id).collect::<Vec<_>>()
    );
}

// ---- multi-tick, every order ----------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    Open(u8),
    Close(usize),
    Wait(i64),
    /// The socket drops.
    Drop,
    /// The socket reconnects and its snapshot completes.
    Reconnect,
    /// One page of the running requery answers (`true`: it fails).
    RequeryPage(bool),
    /// The first page of the current load answers (it was read at the load's start).
    FirstPage,
    /// The user changes the filter (same filter again: a new load).
    Reload,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0u8..2).prop_map(Op::Open),
        4 => (0usize..16).prop_map(Op::Close),
        2 => (1i64..(3 * HOUR)).prop_map(Op::Wait),
        1 => Just(Op::Drop),
        2 => Just(Op::Reconnect),
        4 => proptest::bool::weighted(0.15).prop_map(Op::RequeryPage),
        2 => Just(Op::FirstPage),
        1 => Just(Op::Reload),
    ]
}

struct Running {
    generation: u64,
    r: Query,
    cursor: Option<String>,
    saved_base: Option<i64>,
    pages: usize,
}

struct Page {
    filter: Filter,
    server: Server,
    now: i64,
    feed: Feed,
    query: Query,
    generation: u64,
    /// The first page of the current load, as the server read it at the load's start; `None` once taken.
    pending_first: Option<EventList>,
    connected: bool,
    ever_synced: bool,
    running: Option<Running>,
    again: bool,
    /// A requery page failed at some point (a cut it left may stand until a later complete requery).
    failures: usize,
}

impl Page {
    fn new(filter: Filter) -> Self {
        let query = Query::new(&filter, NOON).expect("query");
        let server = Server::default();
        let pending_first = Some(server.page(&query, None));
        Self {
            filter,
            server,
            now: NOON,
            feed: Feed::default(),
            query,
            generation: 1,
            pending_first,
            connected: false,
            ever_synced: false,
            running: None,
            again: false,
            failures: 0,
        }
    }

    fn load_first(&mut self) {
        self.generation += 1;
        self.feed.clear();
        self.query = Query::new(&self.filter, self.now).expect("query");
        self.pending_first = Some(self.server.page(&self.query, None));
    }

    fn finish_first(&mut self) {
        if let Some(list) = self.pending_first.take() {
            self.feed.first_page(list);
            let deferred = self.feed.take_deferred_requery();
            if self.feed.open_unconfirmed() || deferred {
                self.run_requery();
            }
        }
    }

    fn live(&mut self, e: EventDto) {
        if self.connected {
            let q = self.query.clone();
            self.feed.apply_live(&q, e);
        }
    }

    fn reconnect(&mut self) {
        if self.connected {
            return;
        }
        self.connected = true;
        let requery = self.ever_synced;
        self.ever_synced = true;
        let q = self.query.clone();
        // The feed alone decides (before the first page it says no; `finish_first` runs the deferred requery).
        if self.feed.apply_snapshot(&q, self.server.open(), requery) {
            self.run_requery();
        }
    }

    fn run_requery(&mut self) {
        if self.running.is_some() {
            self.again = true;
            return;
        }
        let lookback = self.feed.requery_lookback();
        let saved_base = self.feed.take_requery_base();
        let Some(r) = self.query.requery_for(saved_base, lookback, self.now) else {
            self.feed.mark_cut();
            self.end_requery();
            return;
        };
        self.running = Some(Running {
            generation: self.generation,
            r,
            cursor: None,
            saved_base,
            pages: 0,
        });
    }

    fn requery_page(&mut self, fail: bool) {
        let Some(mut run) = self.running.take() else {
            return;
        };
        let same = run.generation == self.generation;
        let mut done = false;
        let mut errored = false;
        if same {
            if fail {
                self.failures += 1;
                errored = true;
                run.cursor = None;
                done = true;
            } else {
                let page = self.server.page(&run.r, run.cursor.take().as_deref());
                let next = page.next_cursor.clone();
                self.feed.merge(page.events);
                match next {
                    Some(n) => run.cursor = Some(n),
                    None => done = true,
                }
            }
        } else {
            run.cursor = None;
            done = true;
        }
        run.pages += 1;
        if run.pages >= MAX_PAGES {
            done = true;
        }
        if !done {
            self.running = Some(run);
            return;
        }
        let same = run.generation == self.generation;
        match requery_end(run.cursor.is_some(), errored, same) {
            RequeryEnd::Nothing => {
                if same {
                    self.feed.requery_complete();
                }
            }
            RequeryEnd::MarkCut => self.feed.mark_cut(),
            RequeryEnd::MarkCutAndRestoreBase => self.feed.mark_requery_failed(run.saved_base),
        }
        self.end_requery();
    }

    fn end_requery(&mut self) {
        if std::mem::take(&mut self.again) {
            self.run_requery();
        }
    }

    fn drain(&mut self) {
        self.finish_first();
        while self.running.is_some() {
            self.requery_page(false);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// Whatever the order of first pages, snapshots, requery pages (some failing), live events and reloads, once the
    /// socket is back, the first page is in and every requery has run to its end without failing, the list holds every
    /// matching server event with its real end, or says it is cut.
    #[test]
    fn in_every_order_nothing_is_silently_missing_or_stale(
        cam in 0u8..2,
        range in prop_oneof![Just(Range::Last24h), Just(Range::Last7d), Just(Range::Any)],
        kind in any::<bool>(),
        late_socket in any::<bool>(),
        ops in proptest::collection::vec(op_strategy(), 0..60),
    ) {
        let camera = if cam == 0 { "cam-1" } else { "cam-2" };
        let mut filter = Filter::default().with_range(range).with_camera(Some(camera));
        if kind {
            filter = filter.with_kind(Some("motion"));
        }
        let mut page = Page::new(filter);
        // The socket's first snapshot at the same instant as the first page's read, or (`late_socket`) not yet: its connect
        // is refused or slow, and the first snapshot comes whenever a `Reconnect` op or the final reconnect brings it,
        // before or after the first page, with every other op in any order around it (the single order is pinned by
        // `an_event_between_the_first_page_and_a_late_first_snapshot_is_listed`).
        if !late_socket {
            page.reconnect();
        }
        let mut next_id = 1u64;
        for op in &ops {
            match op {
                Op::Open(c) => {
                    page.now += 1_000;
                    let cam = if *c == 0 { "cam-1" } else { "cam-2" };
                    let e = ev(next_id, cam, "motion", page.now, None);
                    next_id += 1;
                    page.server.rows.insert(e.id, e.clone());
                    page.live(e);
                }
                Op::Close(k) => {
                    let open: Vec<u64> = page.server.open().iter().map(|e| e.id).collect();
                    if !open.is_empty() {
                        page.now += 1_000;
                        let id = open[k % open.len()];
                        let mut e = page.server.rows[&id].clone();
                        e.ended_at = Some(page.now.min(e.started_at + HOUR));
                        e.end_reason = Some("stopped".to_owned());
                        page.server.rows.insert(id, e.clone());
                        page.live(e);
                    }
                }
                Op::Wait(d) => {
                    page.now += d;
                    let open: Vec<u64> = page.server.open().iter().map(|e| e.id).collect();
                    for id in open {
                        let mut e = page.server.rows[&id].clone();
                        if page.now - e.started_at >= HOUR {
                            e.ended_at = Some(e.started_at + HOUR);
                            e.end_reason = Some("max_duration".to_owned());
                            page.server.rows.insert(id, e.clone());
                            page.live(e);
                        }
                    }
                }
                Op::Drop => page.connected = false,
                Op::Reconnect => page.reconnect(),
                Op::RequeryPage(fail) => page.requery_page(*fail),
                Op::FirstPage => page.finish_first(),
                Op::Reload => page.load_first(),
            }
        }
        // The end: the first page in, every requery finished; then the socket back (a final reconnect if it is away) and
        // every requery finished again.
        page.drain();
        if !page.connected {
            page.reconnect();
        }
        page.drain();
        if !page.feed.is_cut() {
            let q = page.query.clone();
            for e in page.server.rows.values().filter(|e| matches(&q, e)) {
                let card = page.feed.cards().iter().find(|c| c.id == e.id);
                prop_assert!(
                    card.is_some(),
                    "event {} ({:?}..{:?}) missing; now {}; cards {:?}",
                    e.id, e.started_at - NOON, e.ended_at.map(|x| x - NOON), page.now - NOON,
                    page.feed.cards().iter().map(|c| (c.id, c.ended_at.is_some())).collect::<Vec<_>>()
                );
                prop_assert_eq!(card.expect("card").ended_at, e.ended_at, "event {} end", e.id);
            }
        }
        // A FALSE cut: the list says it is cut while every matching event is listed, no cap can have been reached (a few
        // dozen events against ten pages of fifty and 600 cards) and no requery page failed. A busy page cut on load by a
        // requery that raced the first page hid like this.
        if page.feed.is_cut() && page.failures == 0 {
            let q = page.query.clone();
            let all_listed = page.server.rows.values().filter(|e| matches(&q, e)).all(|e| {
                page.feed.cards().iter().any(|c| c.id == e.id && c.ended_at == e.ended_at)
            });
            prop_assert!(
                !all_listed,
                "false cut: everything is listed, no cap reached and nothing failed ({} cards)",
                page.feed.cards().len()
            );
        }
        // No card that the filter excludes.
        for c in page.feed.cards() {
            prop_assert!(page.query.matches_live(c), "card {} does not match", c.id);
        }
    }
}
