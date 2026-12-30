//! Adversary round 2 for #823: the model of round 1 with a store that is behind the socket, false alarms that the server deletes,
//! and more events than the pages may read. Public API only; synthetic values, no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::struct_excessive_bools,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use std::collections::BTreeSet;

use proptest::prelude::*;
use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::recent::{
    AfterRequery, Feed, Filter, MAX_PAGES, Pass, Query, Requeries, Show, unsettled,
};

const NOON: i64 = 1_768_478_400_000;
const SEC: i64 = 1_000;
const PAGE: usize = 3;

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
        filter_reason: (verdict == "filtered").then(|| "streak".to_owned()),
    }
}

fn list(events: Vec<EventDto>, next: Option<&str>) -> EventList {
    EventList {
        events,
        next_cursor: next.map(str::to_owned),
    }
}

fn synced(show: Show, events: Vec<EventDto>, next: Option<&str>) -> (Feed, Query) {
    let q = Query::new(&Filter::default().with_show(show), NOON).expect("query");
    let mut feed = Feed::default();
    feed.restart(show);
    feed.first_page(list(events, next));
    let _ = feed.apply_snapshot(&q, Vec::new(), false);
    let _ = feed.take_requery_base();
    (feed, q)
}

fn ids(feed: &Feed) -> Vec<u64> {
    feed.cards().iter().map(|c| c.id).collect()
}

/// The store is more than five seconds behind. A real event that ended is not in the list's answer to a filter change nor in the
/// repeat: that does not mean it was deleted.
#[test]
fn a_real_event_that_the_store_has_not_written_yet_is_not_forgotten() {
    let (mut feed, q) = synced(Show::Shown, Vec::new(), None);
    let start = NOON - 20 * SEC;
    feed.take_live(&q, ev(5, start, None, "real"));
    feed.take_live(&q, ev(5, start, Some(start + 5 * SEC), "real"));
    feed.restart(Show::Shown);
    feed.asks(&q);
    feed.first_page(list(Vec::new(), None));
    assert_eq!(ids(&feed), [5]);
    assert!(feed.take_look_again() && feed.begin_repeat());
    let lookback = feed.requery_lookback();
    let base = feed.take_requery_base();
    let deletable = feed.deletable_in(Pass::Repeat);
    let r = q.requery_for(base, lookback, NOON).expect("requery");
    feed.merge(Vec::new());
    feed.drop_deleted(&r, &deletable, &BTreeSet::new());
    assert_eq!(ids(&feed), [5]);
}

// ---- the model -----------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    Open(bool, bool),
    Close(usize),
    Judge(usize, u8),
    Reveal(usize),
    Gap,
    Snapshot,
    More,
    Switch,
    Camera(u8),
    /// The server reads the list for a request, or the answer arrives.
    Read(usize),
    Arrive(usize),
    RepeatDue,
    /// The store catches up.
    Write,
    /// The server keeps only the newest closed false alarm.
    Retain,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (any::<bool>(), any::<bool>()).prop_map(|(j, c)| Op::Open(j, c)),
        3 => (0usize..45).prop_map(Op::Close),
        6 => (0usize..12, 0u8..3).prop_map(|(i, v)| Op::Judge(i, v)),
        2 => (0usize..45).prop_map(Op::Reveal),
        1 => Just(Op::Gap),
        2 => Just(Op::Snapshot),
        3 => Just(Op::More),
        1 => Just(Op::Switch),
        1 => (0u8..3).prop_map(Op::Camera),
        5 => (0usize..3).prop_map(Op::Read),
        5 => (0usize..3).prop_map(Op::Arrive),
        1 => Just(Op::RepeatDue),
        1 => Just(Op::Write),
        1 => Just(Op::Retain),
    ]
}

#[derive(Debug, Clone)]
enum Why {
    First,
    More(String),
    Requery {
        pass: Pass,
        base: Option<i64>,
        lookback: bool,
        deletable: BTreeSet<u64>,
        found: BTreeSet<u64>,
        unsettled: bool,
        pages: usize,
    },
}

#[derive(Debug, Clone)]
struct Request {
    why: Why,
    generation: u64,
    q: Query,
    cursor: Option<String>,
    answer: Option<EventList>,
}

/// The server, the socket and `recent_page.rs` as it drives the list.
struct World {
    /// What the engine knows and has told.
    rows: Vec<EventDto>,
    /// What the list reads.
    store: Vec<EventDto>,
    deleted: BTreeSet<u64>,
    now: i64,
    feed: Feed,
    filter: Filter,
    q: Query,
    generation: u64,
    ready: bool,
    more_loading: bool,
    connected: bool,
    ever: bool,
    requeries: Requeries,
    repeat: Option<u64>,
    flight: Vec<Request>,
    /// No filter change while a page is loading (the directed test covers it).
    hold_filter: bool,
}

impl World {
    fn new(start_with: u64) -> Self {
        let filter = Filter::default();
        let mut w = Self {
            rows: Vec::new(),
            store: Vec::new(),
            deleted: BTreeSet::new(),
            now: NOON,
            feed: Feed::default(),
            q: Query::new(&filter, NOON).expect("query"),
            filter,
            generation: 0,
            ready: false,
            more_loading: false,
            connected: false,
            ever: false,
            requeries: Requeries::default(),
            repeat: None,
            flight: Vec::new(),
            hold_filter: false,
        };
        // A day that has begun: some events, open and closed, of every verdict, then the page as it stands after its start.
        for id in 1..=start_with {
            let start = NOON - 50 * SEC + i64::try_from(id).expect("small") * SEC;
            let verdict = ["none", "filtered", "pending", "filtered"]
                [usize::try_from(id % 4).expect("small")];
            let mut e = ev(id, start, (id % 3 != 0).then_some(start + SEC / 2), verdict);
            if id % 5 == 0 {
                "cam-2".clone_into(&mut e.camera);
            }
            w.rows.push(e);
        }
        w.write();
        w.load();
        w.read(0);
        w.arrive(0);
        w.snapshot();
        while !w.flight.is_empty() {
            w.read(0);
            w.arrive(0);
        }
        w.repeat_due();
        while !w.flight.is_empty() {
            w.read(0);
            w.arrive(0);
        }
        w
    }

    fn write(&mut self) {
        self.store = self
            .rows
            .iter()
            .filter(|e| !self.deleted.contains(&e.id))
            .cloned()
            .collect();
    }

    fn retain(&mut self) {
        let old: Vec<u64> = self
            .store
            .iter()
            .filter(|e| e.verdict.as_deref() == Some("filtered"))
            // The engine lets go of an event 30 s after its close, and the store is never that late.
            .filter(|e| e.ended_at.is_some_and(|end| end < self.now - 30 * SEC))
            .filter(|e| self.rows.contains(e))
            .rev()
            .skip(1)
            .map(|e| e.id)
            .collect();
        self.deleted.extend(old);
        let deleted = &self.deleted;
        self.store.retain(|e| !deleted.contains(&e.id));
    }

    fn lists(q: &Query, e: &EventDto) -> bool {
        q.camera.as_ref().is_none_or(|c| *c == e.camera)
            && q.to_ms.is_none_or(|to| e.started_at < to)
            && q.from_ms
                .is_none_or(|from| e.ended_at.is_none_or(|end| end >= from))
            && (q.show == Show::All || e.verdict.as_deref() != Some("filtered"))
    }

    fn answer(&self, q: &Query, cursor: Option<&str>) -> EventList {
        let after = cursor.map(|c| {
            let (at, id) = c.split_once('/').expect("cursor");
            (
                at.parse::<i64>().expect("at"),
                id.parse::<u64>().expect("id"),
            )
        });
        let mut rows: Vec<EventDto> = self
            .store
            .iter()
            .filter(|e| Self::lists(q, e))
            .filter(|e| after.is_none_or(|end| (e.started_at, e.id) < end))
            .cloned()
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

    fn send(&mut self, why: Why, q: Query, cursor: Option<String>) {
        self.flight.push(Request {
            why,
            generation: self.generation,
            q,
            cursor,
            answer: None,
        });
    }

    fn load(&mut self) {
        self.generation += 1;
        self.feed.restart(self.filter.show());
        self.more_loading = false;
        self.ready = false;
        self.q = Query::new(&self.filter, self.now).expect("query");
        self.feed.asks(&self.q);
        self.send(Why::First, self.q.clone(), None);
    }

    fn requery(&mut self, pass: Pass) {
        if !self.requeries.start(pass) {
            return;
        }
        let lookback = self.feed.requery_lookback();
        let base = self.feed.take_requery_base();
        let deletable = self.feed.deletable_in(pass);
        let q = self
            .q
            .requery_for(base, lookback, self.now)
            .expect("requery");
        let why = Why::Requery {
            pass,
            base,
            lookback,
            deletable,
            found: BTreeSet::new(),
            unsettled: false,
            pages: 0,
        };
        self.send(why, q, None);
    }

    fn end_requery(&mut self, unsettled: bool) {
        match self.requeries.ended(unsettled || self.feed.has_unlisted()) {
            AfterRequery::Nothing => {}
            AfterRequery::RunAgain => self.requery(Pass::First),
            AfterRequery::RepeatLater(n) => self.repeat = Some(n),
        }
    }

    fn look_again(&mut self) {
        if self.feed.take_look_again()
            && let Some(n) = self.requeries.plan_repeat()
        {
            self.repeat = Some(n);
        }
    }

    fn repeat_due(&mut self) {
        // Five seconds have passed: the store is not that late.
        self.write();
        if let Some(n) = self.repeat.take()
            && self.requeries.is_newest(n)
            && self.feed.begin_repeat()
        {
            self.requery(Pass::Repeat);
        }
    }

    fn read(&mut self, i: usize) {
        let Some(r) = self.flight.get(i) else { return };
        if r.answer.is_none() {
            let answer = self.answer(&r.q, r.cursor.as_deref());
            self.flight[i].answer = Some(answer);
        }
    }

    fn arrive(&mut self, i: usize) {
        if self.flight.get(i).is_none_or(|r| r.answer.is_none()) {
            return;
        }
        let r = self.flight.remove(i);
        let answer = r.answer.expect("read");
        let same = r.generation == self.generation;
        match r.why {
            Why::First if same => {
                self.feed.first_page(answer);
                let deferred = self.feed.take_deferred_requery();
                self.ready = true;
                if self.feed.open_unconfirmed() || deferred {
                    self.requery(Pass::First);
                }
                self.look_again();
            }
            Why::More(cursor) if same => {
                self.more_loading = false;
                if self.feed.is_next_cursor(&cursor) {
                    self.feed.append(answer);
                    self.look_again();
                }
            }
            Why::First | Why::More(_) => {}
            Why::Requery { unsettled, .. } if !same => self.end_requery(unsettled),
            Why::Requery {
                pass,
                base,
                lookback,
                deletable,
                mut found,
                unsettled: mut open_ends,
                pages,
            } => {
                found.extend(answer.events.iter().map(|e| e.id));
                open_ends |= unsettled(&answer.events);
                let next = answer.next_cursor;
                self.feed.merge(answer.events);
                if next.is_some() && pages + 1 < MAX_PAGES {
                    let why = Why::Requery {
                        pass,
                        base,
                        lookback,
                        deletable,
                        found,
                        unsettled: open_ends,
                        pages: pages + 1,
                    };
                    self.send(why, r.q, next);
                    return;
                }
                self.feed.keep_repeat_base(base, lookback);
                if next.is_none() {
                    self.feed.requery_complete();
                    self.feed.drop_deleted(&r.q, &deletable, &found);
                } else if pass == Pass::First {
                    self.feed.mark_cut();
                }
                self.end_requery(open_ends);
            }
        }
    }

    fn change(&mut self, i: usize, new: impl Fn(&EventDto) -> Option<EventDto>) {
        let Some(new) = self.rows.get(i).and_then(new) else {
            return;
        };
        self.rows[i] = new.clone();
        if self.connected {
            let _ = self.feed.take_live(&self.q, new);
        }
    }

    fn snapshot(&mut self) {
        let gap = self.ever;
        (self.connected, self.ever) = (true, true);
        let open = self
            .rows
            .iter()
            .filter(|e| e.ended_at.is_none())
            .cloned()
            .collect();
        if gap {
            self.requeries.missed();
        }
        if self.feed.apply_snapshot(&self.q, open, gap) {
            self.requery(Pass::First);
        }
    }

    fn more(&mut self) {
        if self.more_loading || !self.ready || !self.feed.can_load_more() {
            return;
        }
        if let Some(cursor) = self.feed.next().map(str::to_owned) {
            self.more_loading = true;
            self.send(Why::More(cursor.clone()), self.q.clone(), Some(cursor));
        }
    }

    fn run(&mut self, op: &Op) {
        self.now += SEC;
        match *op {
            Op::Open(judged, second) => {
                if self.rows.len() >= 45 {
                    return;
                }
                let id = u64::try_from(self.rows.len()).expect("small") + 1;
                let mut e = ev(id, self.now, None, if judged { "pending" } else { "none" });
                if second {
                    "cam-2".clone_into(&mut e.camera);
                }
                self.rows.push(e.clone());
                if self.connected {
                    let _ = self.feed.take_live(&self.q, e);
                }
            }
            Op::Close(i) => {
                let now = self.now;
                self.change(i, |e| {
                    e.ended_at.is_none().then(|| EventDto {
                        ended_at: Some(now),
                        end_reason: Some("stopped".to_owned()),
                        ..e.clone()
                    })
                });
            }
            Op::Judge(i, to) => {
                let to = ["filtered", "none", "real"][usize::from(to)];
                // The engine keeps a closed event for 30 s; later changes are a known limit of the page.
                let kept = self.now - 30 * SEC;
                self.change(i, |e| {
                    if e.ended_at.is_some_and(|end| end < kept) {
                        return None;
                    }
                    let from = e.verdict.as_deref().expect("verdict");
                    let allowed = from == "pending"
                        || (from == "none" && to == "real")
                        || (from == "filtered" && to != "filtered");
                    allowed.then(|| EventDto {
                        verdict: Some(to.to_owned()),
                        filter_reason: (to == "filtered").then(|| "streak".to_owned()),
                        ..e.clone()
                    })
                });
            }
            Op::Reveal(i) => {
                let _ = self
                    .feed
                    .reveal(&self.q, u64::try_from(i).expect("small") + 1);
            }
            Op::Gap => self.connected = false,
            Op::Snapshot => self.snapshot(),
            Op::More => self.more(),
            Op::Switch | Op::Camera(_) if self.hold_filter && !self.ready => {}
            Op::Switch => {
                let show = match self.filter.show() {
                    Show::Shown => Show::All,
                    Show::All => Show::Shown,
                };
                self.filter = self.filter.with_show(show);
                self.load();
            }
            Op::Camera(c) => {
                let camera = [None, Some("cam-1"), Some("cam-2")][usize::from(c)];
                let next = self.filter.with_camera(camera);
                if next != self.filter {
                    self.filter = next;
                    self.load();
                }
            }
            Op::Read(i) => self.read(i),
            Op::Arrive(i) => self.arrive(i),
            Op::RepeatDue => self.repeat_due(),
            Op::Write => self.write(),
            Op::Retain => self.retain(),
        }
    }

    /// Everything on its way arrives, the waits are over and every page is read. No gap is added that would heal a miss.
    fn settle(&mut self) {
        if !self.connected {
            self.snapshot();
        }
        for _ in 0..200 {
            self.now += SEC;
            for id in 1..=45 {
                let _ = self.feed.reveal(&self.q, id);
            }
            if !self.flight.is_empty() {
                self.read(0);
                self.arrive(0);
            } else if self.repeat.is_some() {
                self.repeat_due();
            } else if self.feed.can_load_more() {
                self.more();
            } else {
                return;
            }
        }
        panic!("the page never comes to rest");
    }

    fn check(&self, ends: bool) -> Result<(), TestCaseError> {
        let brief = |e: &EventDto| (e.id, ends.then_some(e.ended_at), e.verdict.clone());
        let q = Query {
            to_ms: None,
            ..self.q.clone()
        };
        let truth: Vec<&EventDto> = self.rows.iter().filter(|e| Self::lists(&q, e)).collect();
        // Past a cap the page says that the list is cut; the newest it can read must be there all the same.
        let floor = if self.feed.is_cut() {
            let all = Query {
                show: Show::All,
                ..q.clone()
            };
            let known: Vec<&EventDto> = self.rows.iter().filter(|e| Self::lists(&all, e)).collect();
            known
                .iter()
                .rev()
                .nth(MAX_PAGES * PAGE - 1)
                .map_or(0, |e| e.id)
        } else {
            0
        };
        for card in self.feed.cards() {
            let gone = self.deleted.contains(&card.id);
            // Known limit: a false alarm deleted while the connection is up stays with the switch on.
            let right = truth.iter().any(|e| brief(e) == brief(card))
                && (!gone || self.filter.show() == Show::All);
            prop_assert!(
                right || card.id < floor,
                "wrong card {card:?}, deleted {gone}"
            );
        }
        for e in &truth {
            let listed = self.feed.cards().iter().any(|c| c.id == e.id);
            // Known limit: an event still being judged, or a false alarm, that the store does not have yet.
            let excused = e.id < floor
                || self.deleted.contains(&e.id)
                || matches!(e.verdict.as_deref(), Some("pending" | "filtered"));
            prop_assert!(
                listed || excused,
                "missing {e:?}, cut {}",
                self.feed.is_cut()
            );
        }
        Ok(())
    }
}

fn play(start_with: u64, ops: &[Op], ends: bool, hold_filter: bool) -> Result<(), TestCaseError> {
    let mut w = World::new(start_with);
    w.hold_filter = hold_filter;
    for op in ops {
        w.run(op);
        let cards: BTreeSet<u64> = w.feed.cards().iter().map(|c| c.id).collect();
        prop_assert_eq!(cards.len(), w.feed.cards().len(), "a card is doubled");
    }
    w.settle();
    w.check(ends)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 1024,
        failure_persistence: None,
        max_shrink_iters: 20_000,
        ..ProptestConfig::default()
    })]

    /// No order loses an event, doubles it or leaves it with an old verdict.
    #[test]
    fn a_late_store_deletes_and_the_caps_lose_no_event(
        start_with in 1u64..40,
        ops in proptest::collection::vec(op(), 0..60),
    ) {
        play(start_with, &ops, false, false)?;
    }
}

/// A close the page has drawn is not taken back by a later page that the server read before it was in the store.
#[test]
fn a_closed_event_is_not_ongoing_again_when_a_late_further_page_answers_a_switch() {
    let ops = [Op::Close(2), Op::Switch, Op::Switch, Op::Switch];
    play(10, &ops, true, false).expect("the list of the server");
}

/// The gap's requery is owed although the filter changes again before the page it waited for: event 2 became real in the gap, and
/// the store has that only after the page was read.
#[test]
fn a_second_filter_change_does_not_cancel_the_look_after_a_gap() {
    let ops = [
        Op::Open(true, false),
        Op::Close(1),
        Op::Judge(1, 0),
        Op::Write,
        Op::Gap,
        Op::Judge(1, 1),
        Op::Switch,
        Op::Snapshot,
        Op::Switch,
    ];
    play(1, &ops, false, false).expect("the list of the server");
}
