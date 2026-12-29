//! Adversary round 1 for #829: a model of the server (truth, a store that is behind the socket, a socket that goes away) beside
//! the live page's store, driven as `live.rs` drives it. Whenever nothing is on its way any more, the tiles must be what the
//! server's events make them: no real or doubtful event missing, no false alarm holding a tile. Public API only; synthetic
//! values, no network, no clock.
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

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::event_stream::Step;
use wardenlens_ui::motion::{Ask, ListingRead, Motion, MotionStore, RecapLedger};
use wardenlens_ui::recent::{AfterRequery, Pass, Requeries, unsettled};

const T0: i64 = 1_768_478_400_000;
const WINDOW: i64 = 600_000;
/// One tick is a second: the store has caught up after one, a wait is over after two, a listing is repeated after five.
const TICK: i64 = 1_000;
const WAIT_TICKS: i64 = 2;
const REPEAT_TICKS: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum V {
    Pending,
    Filtered,
    None,
    Real,
}

#[derive(Debug, Clone, Copy)]
struct Ev {
    cam: usize,
    start: i64,
    end: Option<i64>,
    v: V,
}

fn cam(n: usize) -> String {
    format!("cam-{n}")
}

fn dto(id: u64, e: &Ev) -> EventDto {
    EventDto {
        id,
        camera: cam(e.cam),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: e.start,
        ended_at: e.end,
        end_reason: e.end.map(|_| "stopped".to_owned()),
        truncated: false,
        verdict: Some(
            match e.v {
                V::Pending => "pending",
                V::Filtered => "filtered",
                V::None => "none",
                V::Real => "real",
            }
            .to_owned(),
        ),
        filter_reason: (e.v == V::Filtered).then(|| "streak".to_owned()),
    }
}

/// The answer on its way.
enum Flight {
    /// The listing, and the unjudged closes from before it was asked for.
    Listing(ListingRead, BTreeSet<u64>),
    /// The false alarms, for the events that the listing left out.
    FalseAlarms(ListingRead, BTreeSet<u64>, ListingRead),
}

struct World {
    ms: i64,
    truth: BTreeMap<u64, Ev>,
    stored: BTreeMap<u64, Ev>,
    connected: bool,
    ever: bool,
    // The page, as `live.rs` has it.
    store: MotionStore,
    ledger: RecapLedger,
    listings: Requeries,
    flight: Option<Flight>,
    repeats: Vec<(i64, u64)>,
    waits: Vec<(i64, String, u64)>,
}

impl World {
    /// The page loads: the listing is read now, its answer comes later. The socket is not open yet.
    fn load(truth: BTreeMap<u64, Ev>, ms: i64) -> Self {
        let mut w = Self {
            ms,
            stored: truth.clone(),
            truth,
            connected: false,
            ever: false,
            store: MotionStore::new(),
            ledger: RecapLedger::new(),
            listings: Requeries::default(),
            flight: None,
            repeats: vec![],
            waits: vec![],
        };
        w.ask(Pass::First);
        w
    }

    fn mono(&self) -> u64 {
        u64::try_from(self.ms - T0).unwrap() + 1
    }

    fn ask(&mut self, pass: Pass) {
        if !self.listings.start(pass) {
            return;
        }
        let read = self.serve(ListingRead::new());
        self.flight = Some(Flight::Listing(read, self.store.unjudged_closes()));
    }

    /// The server answers the query of `read` from its store, which it reads now.
    fn serve(&self, mut read: ListingRead) -> ListingRead {
        let query = read.query(self.ms).expect("a query");
        let filtered = query.contains(&("show", "filtered".to_owned()));
        let mut events: Vec<EventDto> = self
            .stored
            .iter()
            .filter(|(_, e)| (e.v == V::Filtered) == filtered)
            .map(|(id, e)| dto(*id, e))
            .collect();
        events.sort_by_key(|e| Reverse((e.started_at, e.id)));
        read.take(EventList {
            events,
            next_cursor: None,
        });
        read
    }

    /// The answer arrives: `list_motion` after its reads, and `finish_listing`.
    fn answer(&mut self) {
        let read = match self.flight.take() {
            None => return,
            Some(Flight::Listing(read, unjudged)) => {
                let omitted = self.store.take_listing(&read, &unjudged, self.connected);
                if let Some(alarms) = read.false_alarms(&omitted) {
                    let alarms = self.serve(alarms);
                    self.flight = Some(Flight::FalseAlarms(read, omitted, alarms));
                    return;
                }
                read
            }
            Some(Flight::FalseAlarms(read, omitted, alarms)) => {
                self.store.take_false_alarms(&omitted, &alarms);
                read
            }
        };
        let events = read.into_result().expect("a page");
        let after = self.listings.ended(unsettled(&events));
        let (s, now) = (&self.store, self.ms);
        self.ledger.retain(|c, e| s.recap_candidate(c, e, now));
        match after {
            AfterRequery::Nothing => {}
            AfterRequery::RunAgain => self.ask(Pass::First),
            AfterRequery::RepeatLater(n) => {
                self.repeats.push((self.ms + REPEAT_TICKS * TICK, n));
            }
        }
    }

    fn connect(&mut self, resync: bool) {
        if self.connected && !resync {
            return;
        }
        let requery = self.ever;
        (self.connected, self.ever) = (true, true);
        let open = self
            .truth
            .iter()
            .filter(|(_, e)| e.end.is_none())
            .map(|(id, e)| dto(*id, e))
            .collect();
        self.store.apply_step(&Step::Snapshot { open, requery });
        // Every snapshot is a gap, the first one too.
        self.listings.missed();
        self.ask(Pass::First);
    }

    fn change(&mut self, id: u64, e: Ev) {
        self.truth.insert(id, e);
        if !self.connected {
            return;
        }
        let event = dto(id, &e);
        let told = self.store.take_live(&event);
        if told.recap {
            let now = self.mono();
            self.ledger.defer(&event.camera, id, now);
            assert!(matches!(
                self.ledger.ask(&event.camera, id, now),
                Ask::Wait(_)
            ));
        }
        if told.waits {
            self.waits
                .push((self.ms + WAIT_TICKS * TICK, event.camera, id));
        }
    }

    fn tick(&mut self) {
        self.ms += TICK;
        self.stored = self.truth.clone();
        let now = self.ms;
        for (at, camera, id) in std::mem::take(&mut self.waits) {
            if at <= now {
                self.store.reveal(&camera, id);
            } else {
                self.waits.push((at, camera, id));
            }
        }
        for (at, n) in std::mem::take(&mut self.repeats) {
            if at > now {
                self.repeats.push((at, n));
            } else if self.listings.is_newest(n) {
                self.ask(Pass::Repeat);
            }
        }
    }

    fn quiet(&self) -> bool {
        self.connected && self.flight.is_none() && self.repeats.is_empty() && self.waits.is_empty()
    }

    /// While the socket is open it tells everything that is open, so a tile is red exactly when an event is open that is no false
    /// alarm and does not wait for its verdict, whatever listing is on its way.
    fn check_red(&self) -> Result<(), String> {
        for n in 0..3 {
            let want = self.truth.iter().any(|(id, e)| {
                let waits = e.v == V::Pending && self.waits.iter().any(|(_, _, w)| w == id);
                e.cam == n && e.end.is_none() && e.v != V::Filtered && !waits
            });
            let got = self.store.state(&cam(n), self.ms, WINDOW) == Motion::Active;
            if self.connected && got != want {
                return Err(format!("{}: red {got}, want {want}", cam(n)));
            }
        }
        Ok(())
    }

    fn settle(&mut self) {
        for _ in 0..40 {
            self.answer();
            self.tick();
        }
        assert!(self.quiet(), "the page comes to rest");
    }

    /// The tiles against the server's events, worked out apart from `MotionStore`.
    fn check(&self) -> Result<(), String> {
        let lists = self.store.lists(self.ms, WINDOW);
        let (mut active, mut recent) = (vec![], vec![]);
        for n in 0..3 {
            let mine: Vec<(u64, &Ev)> = self
                .truth
                .iter()
                .filter(|(_, e)| e.cam == n && e.v != V::Filtered)
                .map(|(id, e)| (*id, e))
                .collect();
            let open = mine
                .iter()
                .filter(|(_, e)| e.end.is_none())
                .map(|(_, e)| e.start)
                .max();
            let last = mine.iter().filter_map(|(_, e)| e.end).max();
            let want = if let Some(start) = open {
                active.push((Reverse(start), cam(n)));
                Motion::Active
            } else if let Some(end) = last {
                recent.push((Reverse(end), cam(n)));
                Motion::Recent
            } else {
                Motion::Idle
            };
            let got = self.store.state(&cam(n), self.ms, WINDOW);
            if got != want {
                return Err(format!("{}: {got:?}, the server has {want:?}", cam(n)));
            }
            let marks: BTreeSet<u64> = self
                .store
                .markers(&cam(n), i64::MIN, i64::MAX, self.ms)
                .iter()
                .map(|m| m.id)
                .collect();
            let ids: BTreeSet<u64> = mine.iter().map(|(id, _)| *id).collect();
            if marks != ids {
                return Err(format!("{}: marks {marks:?}, want {ids:?}", cam(n)));
            }
            let recap = mine
                .iter()
                .filter(|(_, e)| matches!(e.v, V::None | V::Real))
                .filter_map(|(id, e)| e.end.map(|end| (end, *id)))
                .max()
                .map(|(_, id)| id);
            let got = self
                .store
                .recap_event(&cam(n), self.ms, WINDOW)
                .map(|e| e.id);
            if got != recap {
                return Err(format!("{}: recap {got:?}, want {recap:?}", cam(n)));
            }
        }
        active.sort();
        recent.sort();
        let names = |l: Vec<(Reverse<i64>, String)>| l.into_iter().map(|x| x.1).collect::<Vec<_>>();
        if (lists.active.clone(), lists.recent.clone()) != (names(active), names(recent)) {
            return Err(format!("order {lists:?}"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
enum Op {
    Open(usize, bool),
    Judge(usize, u8),
    Close(usize),
    Lose,
    Connect,
    Resync,
    Answer,
    Tick,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0..3_usize, prop::bool::weighted(0.8)).prop_map(|(c, p)| Op::Open(c, p)),
        5 => (any::<usize>(), 0..3_u8).prop_map(|(n, v)| Op::Judge(n, v)),
        4 => any::<usize>().prop_map(Op::Close),
        1 => Just(Op::Lose),
        2 => Just(Op::Connect),
        1 => Just(Op::Resync),
        3 => Just(Op::Answer),
        5 => Just(Op::Tick),
    ]
}

fn judged(from: V, pick: u8) -> V {
    let to: &[V] = match from {
        V::Pending => &[V::Filtered, V::None, V::Real],
        V::Filtered => &[V::None, V::Real, V::Filtered],
        V::None | V::Real => &[V::Real],
    };
    to[usize::from(pick) % to.len()]
}

/// The socket's first snapshot comes with the first listing's read; after that anything goes.
#[test]
fn the_tiles_are_what_the_servers_events_make_them_whenever_the_page_is_at_rest() {
    let (gap_verdicts, dropped, rests) = (Cell::new(0), Cell::new(0), Cell::new(0));
    let mut runner = TestRunner::new(Config {
        cases: 4_000,
        failure_persistence: None,
        ..Config::default()
    });
    let result = runner.run(&prop::collection::vec(op(), 1..45), |ops| {
        let mut w = World::load(BTreeMap::new(), T0);
        w.connect(false);
        let mut next = 1;
        for op in ops {
            // No two changes at one time, so the order of the tiles is defined.
            w.ms += 1;
            match op {
                // Below the cap of 32 events a camera.
                Op::Open(cam, pending) => {
                    let v = if pending { V::Pending } else { V::None };
                    let start = w.ms;
                    w.change(
                        next,
                        Ev {
                            cam,
                            start,
                            end: None,
                            v,
                        },
                    );
                    next += 1;
                }
                Op::Judge(n, pick) if !w.truth.is_empty() => {
                    let (id, e) = w.truth.iter().nth(n % w.truth.len()).unwrap();
                    let (id, mut e) = (*id, *e);
                    let to = judged(e.v, pick);
                    if to != e.v {
                        if !w.connected && e.end.is_some() {
                            gap_verdicts.set(gap_verdicts.get() + 1);
                            if e.v == V::Pending && to == V::Filtered {
                                dropped.set(dropped.get() + 1);
                            }
                        }
                        e.v = to;
                        w.change(id, e);
                    }
                }
                Op::Close(n) => {
                    let open: Vec<u64> = w
                        .truth
                        .iter()
                        .filter(|(_, e)| e.end.is_none())
                        .map(|(id, _)| *id)
                        .collect();
                    if !open.is_empty() {
                        let id = open[n % open.len()];
                        let mut e = w.truth[&id];
                        e.end = Some(w.ms);
                        w.change(id, e);
                    }
                }
                Op::Lose => w.connected = false,
                Op::Connect => w.connect(false),
                Op::Resync if w.connected => w.connect(true),
                Op::Answer => w.answer(),
                Op::Tick => w.tick(),
                Op::Judge(..) | Op::Resync => {}
            }
            w.check_red().map_err(TestCaseError::fail)?;
            if w.quiet() {
                rests.set(rests.get() + 1);
                w.check().map_err(TestCaseError::fail)?;
            }
        }
        w.connect(false);
        w.settle();
        w.check().map_err(TestCaseError::fail)
    });
    if let Err(e) = result {
        panic!("{e}");
    }
    assert!(gap_verdicts.get() > 200, "{}", gap_verdicts.get());
    assert!(dropped.get() > 60, "{}", dropped.get());
    assert!(rests.get() > 100, "{}", rests.get());
}

fn one(end: Option<i64>, v: V) -> BTreeMap<u64, Ev> {
    let start = T0 - 20_000;
    BTreeMap::from([(
        1,
        Ev {
            cam: 0,
            start,
            end,
            v,
        },
    )])
}

/// The page loads, its socket is refused for some seconds (a full server, a proxy), and a closed event gets its verdict in
/// between. Every pair of a verdict at the load and one before the first snapshot.
fn late_first_snapshot(before: V, after: V, ticks: usize) -> Result<(), String> {
    let mut w = World::load(one(Some(T0 - 3_000), before), T0);
    w.answer();
    for _ in 0..ticks {
        w.tick();
        w.answer();
    }
    let mut e = w.truth[&1];
    e.v = after;
    w.change(1, e);
    w.tick();
    w.connect(false);
    w.settle();
    w.check()
}

#[test]
fn a_false_alarm_judged_before_a_late_first_snapshot_does_not_hold_the_tile() {
    assert_eq!(late_first_snapshot(V::Pending, V::Filtered, 6), Ok(()));
}

#[test]
fn an_event_that_turns_real_before_a_late_first_snapshot_is_on_the_tile() {
    assert_eq!(late_first_snapshot(V::Filtered, V::Real, 6), Ok(()));
}

#[test]
fn an_event_judged_real_before_a_late_first_snapshot_has_its_recap() {
    assert_eq!(late_first_snapshot(V::Pending, V::Real, 6), Ok(()));
}

/// Judged within the 5 s to the repeat of the listing: the repeat finds it.
#[test]
fn a_verdict_soon_after_the_first_listing_is_found_by_its_repeat() {
    for after in [V::Filtered, V::None, V::Real] {
        assert_eq!(
            late_first_snapshot(V::Pending, after, 1),
            Ok(()),
            "{after:?}"
        );
    }
}

/// The first listing has the event open, it closes, the snapshot leaves it out, and the listing that asks how it ended still
/// finds it open because the store is behind the socket.
#[test]
fn an_event_that_closes_at_the_first_snapshot_is_not_lost_when_the_store_is_behind() {
    for v in [V::Pending, V::None, V::Real] {
        let mut w = World::load(one(None, v), T0);
        w.answer();
        let mut e = w.truth[&1];
        e.end = Some(T0);
        w.change(1, e);
        w.connect(false);
        w.settle();
        assert_eq!(w.check(), Ok(()), "{v:?}");
    }
}

/// The same gap without any verdict: an event that opened and closed between the listing and the first snapshot.
#[test]
fn an_event_that_came_and_went_before_a_late_first_snapshot_is_on_the_tile() {
    let mut w = World::load(BTreeMap::new(), T0);
    w.answer();
    w.tick();
    w.truth = one(Some(w.ms), V::None);
    w.tick();
    w.connect(false);
    w.settle();
    assert_eq!(w.check(), Ok(()));
}
