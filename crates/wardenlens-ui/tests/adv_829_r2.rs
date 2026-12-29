//! Adversary round 2 for #829: the model of round 1 with a socket that opens at any time after the load, reads that fail or stop
//! half way, and false alarms that the server deletes. Public API only; synthetic values, no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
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
    /// Every event that was a false alarm at some time.
    ever_filtered: BTreeSet<u64>,
    deleted: BTreeSet<u64>,
    /// Closed and shown for sure: the socket told this page so.
    told_real: BTreeSet<u64>,
    reads: usize,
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
            ever_filtered: BTreeSet::new(),
            deleted: BTreeSet::new(),
            told_real: BTreeSet::new(),
            reads: 0,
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
        self.reads += 1;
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
        let events = read.into_result().unwrap_or_default();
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
        if e.v == V::Filtered {
            self.ever_filtered.insert(id);
        }
        if self.connected && e.v == V::Real && e.end.is_some() {
            self.told_real.insert(id);
        }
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

    /// The read on its way fails, at its first page or after it.
    fn fail(&mut self, half: bool) {
        let cut = |read: ListingRead, ms: i64| {
            let mut cut = ListingRead::new();
            cut.query(ms).expect("a query");
            if half {
                let events = read.into_events().into_iter().take(1).collect();
                cut.take(EventList {
                    events,
                    next_cursor: Some("c".to_owned()),
                });
            }
            cut.accept(Err::<EventList, ()>(()));
            cut
        };
        let ms = self.ms;
        self.flight = self.flight.take().map(|flight| match flight {
            Flight::Listing(read, unjudged) => Flight::Listing(cut(read, ms), unjudged),
            Flight::FalseAlarms(read, omitted, alarms) => {
                Flight::FalseAlarms(read, omitted, cut(alarms, ms))
            }
        });
        self.answer();
    }

    fn delete(&mut self, n: usize) -> bool {
        let gone: Vec<u64> = self
            .stored
            .iter()
            .filter(|(id, e)| {
                e.v == V::Filtered
                    && e.end.is_some()
                    && self.truth.get(id).is_some_and(|t| t.v == V::Filtered)
            })
            .map(|(id, _)| *id)
            .collect();
        if gone.is_empty() {
            return false;
        }
        let id = gone[n % gone.len()];
        self.truth.remove(&id);
        self.stored.remove(&id);
        self.deleted.insert(id);
        true
    }

    fn marks(&self) -> BTreeSet<u64> {
        (0..3)
            .flat_map(|n| self.store.markers(&cam(n), i64::MIN, i64::MAX, self.ms))
            .map(|m| m.id)
            .collect()
    }

    /// Cameras with a deleted event may show it (accepted): they are left out of the comparison.
    fn blurred(&self, n: usize) -> bool {
        self.store
            .markers(&cam(n), i64::MIN, i64::MAX, self.ms)
            .iter()
            .any(|m| self.deleted.contains(&m.id))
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

    /// The marks and the recap of each camera, and its state, against the server's events.
    fn check(&self) -> Result<(), String> {
        for n in 0..3 {
            let mine: Vec<(u64, &Ev)> = self
                .truth
                .iter()
                .filter(|(_, e)| e.cam == n && e.v != V::Filtered)
                .map(|(id, e)| (*id, e))
                .collect();
            let ids: BTreeSet<u64> = mine.iter().map(|(id, _)| *id).collect();
            let marks: BTreeSet<u64> = self
                .store
                .markers(&cam(n), i64::MIN, i64::MAX, self.ms)
                .iter()
                .map(|m| m.id)
                .filter(|id| !self.deleted.contains(id))
                .collect();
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
            let want = if mine.iter().any(|(_, e)| e.end.is_none()) {
                Motion::Active
            } else if mine.is_empty() {
                Motion::Idle
            } else {
                Motion::Recent
            };
            let got = self.store.state(&cam(n), self.ms, WINDOW);
            if got != want && !self.blurred(n) {
                return Err(format!("{}: {got:?}, the server has {want:?}", cam(n)));
            }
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
    Fail(bool),
    Delete(usize),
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
        4 => Just(Op::Answer),
        1 => any::<bool>().prop_map(Op::Fail),
        2 => any::<usize>().prop_map(Op::Delete),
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

/// The page loads over what is there already; its socket opens when it opens.
#[test]
fn no_order_of_gaps_failed_reads_and_deletions_loses_an_event_or_keeps_a_false_alarm() {
    let [failed, deleted, late, lookups, blurred] = [const { Cell::new(0_u32) }; 5];
    let bump = |c: &Cell<u32>| c.set(c.get() + 1);
    let mut runner = TestRunner::new(Config {
        cases: 3_000,
        failure_persistence: None,
        ..Config::default()
    });
    let before = prop::collection::vec((0..3_usize, any::<bool>(), 0..4_u8), 0..5);
    let all = (before, prop::collection::vec(op(), 1..45));
    let result = runner.run(&all, |(before, ops)| {
        let mut truth = BTreeMap::new();
        for (n, (cam, open, v)) in before.into_iter().enumerate() {
            let start = T0 - 20_000 + i64::try_from(n).unwrap();
            let v = [V::Pending, V::Filtered, V::None, V::Real][usize::from(v)];
            let end = (!open).then_some(start + 9_000);
            truth.insert(u64::try_from(n).unwrap() + 1, Ev { cam, start, end, v });
        }
        let mut next = u64::try_from(truth.len()).unwrap() + 1;
        let mut w = World::load(truth, T0);
        w.ever_filtered = w
            .truth
            .iter()
            .filter(|(_, e)| e.v == V::Filtered)
            .map(|(id, _)| *id)
            .collect();
        for op in ops {
            w.ms += 1;
            let shown = w.marks();
            let mut snapshot = false;
            match op {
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
                        if !w.ever {
                            bump(&late);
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
                Op::Connect => {
                    snapshot = true;
                    w.connect(false);
                }
                Op::Resync if w.connected => {
                    snapshot = true;
                    w.connect(true);
                }
                Op::Answer => w.answer(),
                Op::Fail(half) if w.flight.is_some() => {
                    bump(&failed);
                    w.fail(half);
                }
                Op::Delete(n) => {
                    if w.delete(n) {
                        bump(&deleted);
                    }
                }
                Op::Tick => w.tick(),
                Op::Judge(..) | Op::Resync | Op::Fail(_) => {}
            }
            if matches!(w.flight, Some(Flight::FalseAlarms(..))) {
                bump(&lookups);
            }
            w.check_red().map_err(TestCaseError::fail)?;
            // A snapshot drops what is not open any more until the listing tells its end; nothing else but a false alarm goes.
            let now = w.marks();
            for id in shown.difference(&now).filter(|_| !snapshot) {
                prop_assert!(w.ever_filtered.contains(id), "{id} left the tile");
            }
            for id in &w.told_real {
                prop_assert!(now.contains(id), "{id} was told as real");
            }
        }
        // The socket comes back and the reads work again.
        w.connected = false;
        w.connect(false);
        w.settle();
        if (0..3).any(|n| w.blurred(n)) {
            bump(&blurred);
        }
        w.check().map_err(TestCaseError::fail)
    });
    if let Err(e) = result {
        panic!("{e}");
    }
    for (name, count, least) in [
        ("failed reads", &failed, 500),
        ("deletions", &deleted, 150),
        ("verdicts before the first snapshot", &late, 500),
        ("lookups", &lookups, 150),
        ("deleted events still shown", &blurred, 1),
    ] {
        assert!(count.get() >= least, "{name}: {}", count.get());
    }
}

/// A socket that flaps faster than the listing answers: one read at a time, one more for all the snapshots, one repeat.
#[test]
fn a_flapping_socket_costs_a_bounded_number_of_reads() {
    let mut w = World::load(BTreeMap::new(), T0);
    for _ in 0..50 {
        w.connected = false;
        w.connect(false);
    }
    assert_eq!(w.reads, 1, "while the first is on its way");
    w.settle();
    assert_eq!(w.reads, 3);
}
