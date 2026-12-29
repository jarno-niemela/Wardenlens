//! Adversary round 2 for #603 (PR #621 at 4da0186): the feed alone decides when a snapshot requeries, and the first
//! snapshot's requery counts back only `REQUERY_SLACK_MS`. Public API only; synthetic values; no network, no clock.
//!
//! The page (`recent_page.rs` at 4da0186) is modelled as in `adv_325_r5`, with two differences that widen the orders:
//! the first page's server READ is its own op (a request sent at the load can be read before or after a drop, a reconnect
//! or live events, and answered later still), and an event can become visible late with an earlier start (a pending open
//! of ADR 0007 section 6 rule 7: it keeps its original arrival as `started_at` and opens when a token is due, at most four
//! tokens of ten seconds later).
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
const SEC: i64 = 1_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
/// The longest a pending open waits for its token (ADR 0007: four pending entries, one token per ten seconds).
const PENDING_WAIT_MS: i64 = 40_000;

fn ev(id: u64, cam: &str, start: i64, end: Option<i64>) -> EventDto {
    EventDto {
        id,
        camera: cam.to_owned(),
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
#[derive(Default, Clone)]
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

fn listed_with_end(feed: &Feed, e: &EventDto) -> bool {
    feed.cards()
        .iter()
        .any(|c| c.id == e.id && c.ended_at == e.ended_at)
}

// ---- the page, one await point per op -----------------------------------------------------------------------------

enum First {
    /// The request is on its way; the server has not read it yet.
    Sent,
    /// The server read it; the answer is on its way.
    Read(EventList),
    /// Taken (or there is none).
    Done,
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
    /// The server's (and the browser's) wall clock.
    now: i64,
    feed: Feed,
    query: Query,
    generation: u64,
    first: First,
    connected: bool,
    ever_synced: bool,
    running: Option<Running>,
    again: bool,
    failures: usize,
}

impl Page {
    fn new(filter: Filter, server: Server, now: i64) -> Self {
        let query = Query::new(&filter, now).expect("query");
        Self {
            filter,
            server,
            now,
            feed: Feed::default(),
            query,
            generation: 1,
            first: First::Sent,
            connected: false,
            ever_synced: false,
            running: None,
            again: false,
            failures: 0,
        }
    }

    /// `load_first`: a new generation, the list cleared, the query built now, the request sent.
    fn load_first(&mut self) {
        self.generation += 1;
        self.feed.clear();
        self.query = Query::new(&self.filter, self.now).expect("query");
        self.first = First::Sent;
    }

    fn read_first(&mut self) {
        if matches!(self.first, First::Sent) {
            let q = self.query.clone();
            self.first = First::Read(self.server.page(&q, None));
        }
    }

    /// `finish_first` at 4da0186.
    fn finish_first(&mut self) {
        if !matches!(self.first, First::Read(_)) {
            return;
        }
        if let First::Read(list) = std::mem::replace(&mut self.first, First::Done) {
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

    /// The socket's (re)connect and its snapshot; `on_step` at 4da0186.
    fn reconnect(&mut self) {
        if self.connected {
            return;
        }
        self.connected = true;
        let requery = self.ever_synced;
        self.ever_synced = true;
        let q = self.query.clone();
        let open = self.server.open();
        if self.feed.apply_snapshot(&q, open, requery) {
            self.run_requery();
        }
    }

    /// A `resync` on a live socket: the server dropped messages since `from_seq`; the next snapshot asks for a requery.
    fn resync(&mut self) {
        if self.connected {
            let q = self.query.clone();
            let open = self.server.open();
            if self.feed.apply_snapshot(&q, open, true) {
                self.run_requery();
            }
        }
    }

    /// `run_requery` at 4da0186.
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
                let r = run.r.clone();
                let page = self.server.page(&r, run.cursor.take().as_deref());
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
        self.read_first();
        self.finish_first();
        while self.running.is_some() {
            self.requery_page(false);
        }
    }

    /// Every matching server event is listed with its real end, or the list says it is cut.
    fn missing(&self) -> Vec<u64> {
        if self.feed.is_cut() {
            return vec![];
        }
        self.server
            .rows
            .values()
            .filter(|e| matches(&self.query, e))
            .filter(|e| !listed_with_end(&self.feed, e))
            .map(|e| e.id)
            .collect()
    }

    fn insert(&mut self, e: EventDto) {
        self.server.rows.insert(e.id, e.clone());
        self.live(e);
    }
}

// ---- deterministic orders -----------------------------------------------------------------------------------------

/// A pending open (ADR 0007 rule 7) keeps its original arrival as `started_at` and becomes visible up to 40 s later, here
/// already closed (its stop was recorded while it waited). It becomes visible just after the first page was read and
/// before the late first snapshot: in neither. The late first snapshot's requery counts `REQUERY_SLACK_MS` (60 s) back
/// from the newest card, so it must still reach it.
#[test]
fn a_pending_open_made_visible_between_the_page_and_a_late_first_snapshot_is_listed() {
    let q = Filter::default().with_range(Range::Last24h);
    let mut server = Server::default();
    // The newest card started a second before the read.
    server
        .rows
        .insert(1, ev(1, "cam-1", NOON - SEC, Some(NOON - SEC / 2)));
    let mut page = Page::new(q, server, NOON);
    page.read_first();
    page.finish_first();
    // Visible at NOON + 1 s, started 40 s before the read, closed 1 s later.
    page.now = NOON + SEC;
    let late = ev(
        2,
        "cam-2",
        NOON - PENDING_WAIT_MS,
        Some(NOON - PENDING_WAIT_MS + SEC),
    );
    page.insert(late);
    page.now = NOON + 2 * SEC;
    page.reconnect();
    page.drain();
    assert_eq!(page.missing(), Vec::<u64>::new());
}

/// The same with the snapshot BEFORE the first page arrives (the deferred requery, base from the page's newest event,
/// no lookback) and the page read before the pending open became visible.
#[test]
fn a_pending_open_made_visible_after_the_page_read_is_found_by_the_deferred_requery() {
    let q = Filter::default().with_range(Range::Last24h);
    let mut server = Server::default();
    server
        .rows
        .insert(1, ev(1, "cam-1", NOON - SEC, Some(NOON - SEC / 2)));
    let mut page = Page::new(q, server, NOON);
    page.read_first();
    page.now = NOON + SEC;
    let late = ev(
        2,
        "cam-2",
        NOON - PENDING_WAIT_MS,
        Some(NOON - PENDING_WAIT_MS + SEC),
    );
    page.insert(late);
    page.now = NOON + 2 * SEC;
    page.reconnect();
    page.finish_first();
    page.drain();
    assert_eq!(page.missing(), Vec::<u64>::new());
}

/// A reconnect snapshot during a filter change, where the new load's page was READ before the socket dropped: an event
/// that opened after the read (delivered live, so a card from the socket alone), stayed open through the drop and closed in
/// the gap. The deferred requery has no lookback (its base is the page's newest event), so only the unconfirmed-card rule
/// can lower it to this card's start.
#[test]
fn a_live_only_card_that_closes_in_a_gap_during_a_filter_change_gets_its_end() {
    let f = Filter::default().with_range(Range::Last24h);
    let mut server = Server::default();
    server.rows.insert(
        1,
        ev(1, "cam-1", NOON - 2 * HOUR, Some(NOON - 2 * HOUR + SEC)),
    );
    let mut page = Page::new(f, server, NOON);
    page.reconnect();
    page.read_first();
    page.finish_first();
    page.drain();
    assert_eq!(page.missing(), Vec::<u64>::new());
    // A filter change: the new page is read at once, its answer is slow.
    page.now = NOON + MIN;
    page.load_first();
    page.read_first();
    // X opens (live), the socket drops, X closes 40 minutes later in the gap, many events follow in the gap.
    page.now = NOON + 2 * MIN;
    page.insert(ev(2, "cam-1", page.now, None));
    page.connected = false;
    page.now = NOON + 42 * MIN;
    page.server
        .rows
        .insert(2, ev(2, "cam-1", NOON + 2 * MIN, Some(NOON + 42 * MIN)));
    for i in 0..30u64 {
        let s = NOON + 43 * MIN + i64::try_from(i).expect("i") * SEC;
        page.server
            .rows
            .insert(100 + i, ev(100 + i, "cam-2", s, Some(s + 1)));
    }
    page.now = NOON + 44 * MIN;
    page.reconnect();
    page.finish_first();
    page.drain();
    assert_eq!(page.missing(), Vec::<u64>::new());
}

/// A `resync` (the server dropped this socket's messages) while the first page of a new load is on its way: as above,
/// with the lag starting before the filter change.
#[test]
fn a_resync_during_a_filter_change_lists_the_lag_s_events() {
    let f = Filter::default().with_range(Range::Last24h);
    let mut page = Page::new(f, Server::default(), NOON);
    page.reconnect();
    page.drain();
    // The lag starts: live messages are lost from here (modelled as a disconnected socket that is still "the same").
    page.connected = false;
    page.now = NOON + MIN;
    page.server.rows.insert(1, ev(1, "cam-1", page.now, None));
    page.now = NOON + 2 * MIN;
    page.load_first();
    page.read_first();
    page.now = NOON + 3 * MIN;
    page.server
        .rows
        .insert(1, ev(1, "cam-1", NOON + MIN, Some(NOON + 3 * MIN)));
    page.server.rows.insert(
        2,
        ev(2, "cam-1", NOON + 3 * MIN, Some(NOON + 3 * MIN + SEC)),
    );
    page.connected = true;
    page.resync();
    page.finish_first();
    page.drain();
    assert_eq!(page.missing(), Vec::<u64>::new());
}

/// A busy all-cameras list (one event a second for two hours) whose first snapshot comes after the first page: the late
/// first snapshot's requery is short, so the load is neither cut nor stopped from scrolling.
#[test]
fn a_busy_list_with_a_late_first_snapshot_is_not_cut_on_load() {
    let mut server = Server::default();
    for i in 0..7_200i64 {
        let s = NOON - 2 * HOUR + i * SEC;
        let id = u64::try_from(i).expect("id") + 1;
        server.rows.insert(id, ev(id, "cam-1", s, Some(s + 500)));
    }
    let mut page = Page::new(Filter::default().with_range(Range::Last24h), server, NOON);
    page.read_first();
    page.finish_first();
    page.server.requests = 0;
    page.now = NOON + 5 * SEC;
    page.reconnect();
    page.drain();
    assert!(!page.feed.is_cut(), "cut on load");
    assert!(page.feed.can_load_more(), "infinite scroll stopped");
    // The bound follows from the look-back (#823): 130 s and the 5 s of the gap at one event a second are 135 events, 3 pages
    // of 50. The longer look-back is wanted: with less, a real event whose verdict comes late would be missed.
    assert!(
        page.server.requests <= 3,
        "the late first snapshot cost {} requests",
        page.server.requests
    );
}

/// The wall clock steps back (ADR 0005 section 2 and ADR 0007 section 3: stored times are wall-clock arrival, and the wall
/// clock can step; an NTP correction or a manual change). After the first page was read and before the late first snapshot
/// the server's clock steps back five minutes; an event opens and closes then, dated before the newest card. It is in
/// neither the page nor the snapshot; the late first snapshot's requery counts only 60 s back from the newest card. Before
/// round 2 the same requery counted an hour back and found it; a reconnect still does.
#[ignore = "backward clock step past REQUERY_SLACK_MS during a late first snapshot; #623"]
#[test]
fn an_event_dated_by_a_clock_stepped_back_between_the_page_and_a_late_first_snapshot_is_listed_or_cut()
 {
    let q = Filter::default().with_range(Range::Last24h);
    let mut server = Server::default();
    server
        .rows
        .insert(1, ev(1, "cam-1", NOON - SEC, Some(NOON - SEC / 2)));
    let mut page = Page::new(q, server, NOON);
    page.read_first();
    page.finish_first();
    // The step: NOON + 1 s becomes NOON - 5 min.
    page.now = NOON - 5 * MIN;
    page.insert(ev(2, "cam-2", page.now, Some(page.now + SEC)));
    page.now += 2 * SEC;
    page.reconnect();
    page.drain();
    assert_eq!(
        page.missing(),
        Vec::<u64>::new(),
        "an event in the filter's range is neither listed nor is the list cut"
    );
}

/// The same backward step across a RECONNECT gap is covered (the reconnect counts an hour back): the contrast that shows
/// the late first snapshot's slack is what narrowed.
#[test]
fn an_event_dated_by_a_clock_stepped_back_during_a_reconnect_gap_is_listed() {
    let q = Filter::default().with_range(Range::Last24h);
    let mut server = Server::default();
    server
        .rows
        .insert(1, ev(1, "cam-1", NOON - SEC, Some(NOON - SEC / 2)));
    let mut page = Page::new(q, server, NOON);
    page.reconnect();
    page.drain();
    page.connected = false;
    page.now = NOON - 5 * MIN;
    page.insert(ev(2, "cam-2", page.now, Some(page.now + SEC)));
    page.now += 2 * SEC;
    page.reconnect();
    page.drain();
    assert_eq!(page.missing(), Vec::<u64>::new());
}

// ---- every order, with a separate page read and late-visible pending opens ------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    Open(u8),
    /// A pending open becomes visible now, started `back` ms ago (at most 40 s), already closed or still open.
    LateOpen(u8, i64, bool),
    Close(usize),
    Wait(i64),
    Drop,
    Reconnect,
    Resync,
    RequeryPage(bool),
    ReadFirst,
    FirstPage,
    Reload,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0u8..2).prop_map(Op::Open),
        3 => ((0u8..2), (1i64..=PENDING_WAIT_MS), any::<bool>()).prop_map(|(c, b, k)| Op::LateOpen(c, b, k)),
        4 => (0usize..16).prop_map(Op::Close),
        2 => (1i64..(3 * HOUR)).prop_map(Op::Wait),
        1 => (1i64..(2 * MIN)).prop_map(Op::Wait),
        1 => Just(Op::Drop),
        2 => Just(Op::Reconnect),
        1 => Just(Op::Resync),
        4 => proptest::bool::weighted(0.15).prop_map(Op::RequeryPage),
        2 => Just(Op::ReadFirst),
        2 => Just(Op::FirstPage),
        1 => Just(Op::Reload),
    ]
}

fn cam(c: u8) -> &'static str {
    if c == 0 { "cam-1" } else { "cam-2" }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    /// Whatever the order, once the first page is in, the socket is back and every requery has run to its end, every
    /// matching event is listed with its real end or the list is cut; and a list with no failed requery page is never cut
    /// while it lists everything (a false cut: no cap can be reached by these few dozen events).
    #[test]
    fn with_a_separate_page_read_and_pending_opens_nothing_is_silently_missing(
        c in 0u8..2,
        range in prop_oneof![Just(Range::LastHour), Just(Range::Last24h), Just(Range::Any)],
        kind in any::<bool>(),
        late_socket in any::<bool>(),
        ops in proptest::collection::vec(op_strategy(), 0..60),
    ) {
        let mut filter = Filter::default().with_range(range).with_camera(Some(cam(c)));
        if kind {
            filter = filter.with_kind(Some("motion"));
        }
        let mut page = Page::new(filter, Server::default(), NOON);
        if !late_socket {
            page.reconnect();
        }
        let mut next_id = 1u64;
        for op in &ops {
            match op {
                Op::Open(c) => {
                    page.now += SEC;
                    let e = ev(next_id, cam(*c), page.now, None);
                    next_id += 1;
                    page.insert(e);
                }
                Op::LateOpen(c, back, closed) => {
                    page.now += SEC;
                    let start = page.now - back;
                    let end = closed.then(|| start + back / 2);
                    let e = ev(next_id, cam(*c), start, end);
                    next_id += 1;
                    page.insert(e);
                }
                Op::Close(k) => {
                    let open: Vec<u64> = page.server.open().iter().map(|e| e.id).collect();
                    if !open.is_empty() {
                        page.now += SEC;
                        let id = open[k % open.len()];
                        let mut e = page.server.rows[&id].clone();
                        e.ended_at = Some(page.now.min(e.started_at + HOUR));
                        e.end_reason = Some("stopped".to_owned());
                        page.insert(e);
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
                            page.insert(e);
                        }
                    }
                }
                Op::Drop => page.connected = false,
                Op::Reconnect => page.reconnect(),
                Op::Resync => page.resync(),
                Op::RequeryPage(fail) => page.requery_page(*fail),
                Op::ReadFirst => page.read_first(),
                Op::FirstPage => page.finish_first(),
                Op::Reload => page.load_first(),
            }
        }
        page.drain();
        if !page.connected {
            page.reconnect();
        }
        page.drain();
        let missing = page.missing();
        prop_assert!(
            missing.is_empty(),
            "missing or stale {:?}; now {}; cards {:?}",
            missing,
            page.now - NOON,
            page.feed.cards().iter().map(|c| (c.id, c.ended_at.is_some())).collect::<Vec<_>>()
        );
        if page.feed.is_cut() && page.failures == 0 {
            let q = page.query.clone();
            let all = page.server.rows.values().filter(|e| matches(&q, e)).all(|e| listed_with_end(&page.feed, e));
            prop_assert!(!all, "false cut with {} cards", page.feed.cards().len());
        }
        for card in page.feed.cards() {
            prop_assert!(page.query.matches_live(card), "card {} does not match", card.id);
        }
    }
}
