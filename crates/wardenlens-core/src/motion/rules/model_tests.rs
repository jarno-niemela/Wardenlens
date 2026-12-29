//! The rules against a model that keeps every frame and looks up each sentence of
//! ADR 0019 section 3 in them, and against inputs that make no sense.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::super::scene::{Dice, block};
use super::stage::*;
use super::*;
use crate::time::UnixMs;

/// What the model remembers of the past, in order.
#[derive(Debug, Clone, Copy)]
enum Past {
    Counted {
        at: Arrival,
        moves: bool,
        is_quiet: bool,
    },
    /// A first light step.
    Cleared,
    /// Lost video, or the engine closed the event.
    Forgotten,
}

/// Which end an event waits for, if any.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Closed,
    Open,
    WaitsCalm(Arrival),
    WaitsLost(Arrival),
}

struct Model {
    past: Vec<Past>,
    /// The spread of every frame.
    spreads: Vec<u16>,
    /// Pictures in a row that are equal.
    equal: usize,
    phase: Phase,
    /// Time that counts towards starts: 120 s are one.
    credit: u64,
    now: u64,
    hold_until: Option<u64>,
    event: Option<u64>,
    needs_connected: bool,
    next: Option<u64>,
    newest: Option<u64>,
    watch: Option<Watch>,
}

const START: u64 = 120_000;

impl Model {
    fn new() -> Self {
        Self {
            past: vec![],
            spreads: vec![],
            equal: 0,
            phase: Phase::Closed,
            credit: 10 * START,
            now: 0,
            hold_until: None,
            event: None,
            needs_connected: false,
            next: None,
            newest: None,
            watch: None,
        }
    }

    fn pass(&mut self, now: u64) {
        let now = now.max(self.now);
        self.credit = (self.credit + now - self.now).min(10 * START);
        self.now = now;
    }

    fn pay(&mut self) {
        if self.credit >= START {
            self.credit -= START;
        }
    }

    /// Counted frames since the last thing that `stops`, newest first.
    fn since(&self, stops: fn(&Past) -> bool) -> impl Iterator<Item = (Arrival, bool, bool)> {
        self.past
            .iter()
            .rev()
            .take_while(move |p| !stops(p))
            .filter_map(|p| match *p {
                Past::Counted {
                    at,
                    moves,
                    is_quiet,
                } => Some((at, moves, is_quiet)),
                _ => None,
            })
    }

    /// Those in which nothing moved, up to the last that moved.
    fn still(&self) -> impl Iterator<Item = bool> {
        let all = self.since(|p| matches!(p, Past::Forgotten));
        all.take_while(|f| !f.1).map(|f| f.2)
    }

    fn is_blind(&self) -> bool {
        // Blind frames since the last clear one, and it stays blind until then.
        let since = self
            .spreads
            .iter()
            .rev()
            .take_while(|spread| **spread < 600);
        since.filter(|spread| **spread < 500).count() >= 25
    }

    fn lose(&mut self) {
        if self.phase == Phase::Open {
            let last = self.past.iter().rev().find_map(|p| match *p {
                Past::Counted {
                    at,
                    moves,
                    is_quiet,
                } if moves || is_quiet => Some(at),
                _ => None,
            });
            self.phase = Phase::WaitsLost(last.unwrap());
        }
        self.past.push(Past::Forgotten);
    }

    fn end(&mut self, out: &mut Vec<MotionSignal>) {
        if self.credit < START {
            return;
        }
        match self.phase {
            Phase::WaitsCalm(at) => {
                self.hold_until = Some(self.now + 5_000);
                out.push(MotionSignal::Inactive(at));
            }
            Phase::WaitsLost(at) => {
                self.hold_until = None;
                self.needs_connected = true;
                out.push(MotionSignal::Lost(at));
            }
            _ => return,
        }
        self.phase = Phase::Closed;
    }

    fn observe(&mut self, picture: Picture, number: u64, at: Arrival, out: &mut Vec<MotionSignal>) {
        self.pass(at.mono.as_millis());
        self.newest = self.newest.max(Some(at.mono.as_millis()));
        let is_gap = self.next.is_some_and(|next| next != number);
        self.next = Some(number + 1);
        if is_gap {
            self.lose();
        }
        self.spreads.push(picture.spread);
        self.equal = if picture.is_repeat && !is_gap && self.equal > 0 {
            self.equal + 1
        } else {
            1
        };
        self.watch = Some(if picture.shot == Shot::WarmUp {
            Watch::WarmingUp
        } else if self.equal >= 300 {
            Watch::NotWatching(NotWatching::PictureFrozen)
        } else if self.is_blind() {
            Watch::NotWatching(NotWatching::PicturePlain)
        } else {
            Watch::Watching
        });
        let moves = match picture.shot {
            Shot::WarmUp => {
                self.lose();
                return self.end(out);
            }
            Shot::Step => {
                self.past.push(Past::Cleared);
                return self.end(out);
            }
            Shot::FurtherStep => true,
            Shot::Cells(cells) => cells.len() >= 2, // the test shows single blobs
        };
        if std::mem::take(&mut self.needs_connected) {
            out.push(MotionSignal::Connected(at));
        }
        let least = if self.is_blind() { 600 } else { 500 };
        let is_quiet = !moves && picture.spread >= least;
        self.past.push(Past::Counted {
            at,
            moves,
            is_quiet,
        });

        let latest: Vec<_> = self
            .since(|p| !matches!(p, Past::Counted { .. }))
            .take(5)
            .collect();
        let moving: Vec<_> = latest.iter().filter(|f| f.1).collect();
        let is_start = moving.len() >= 3;
        match self.phase {
            Phase::Closed if is_start => {
                self.phase = Phase::Open;
                if self.hold_until.is_none_or(|until| self.now >= until) {
                    self.pay();
                    self.event = None;
                }
                return out.push(MotionSignal::Active(moving.last().unwrap().0));
            }
            Phase::Closed => {}
            Phase::WaitsCalm(_) if moves => self.phase = Phase::Open,
            _ if is_start => self.phase = Phase::Open,
            _ => {}
        }
        if self.phase == Phase::Open {
            let quiet = self.still().filter(|is_quiet| *is_quiet).count();
            if quiet >= 10 {
                self.phase = Phase::WaitsCalm(self.last_moving());
            } else if self.still().count() >= 25 {
                self.lose();
            }
        }
        self.end(out);
    }

    fn last_moving(&self) -> Arrival {
        let mut past = self.past.iter().rev();
        past.find_map(|p| match *p {
            Past::Counted {
                at, moves: true, ..
            } => Some(at),
            _ => None,
        })
        .unwrap()
    }

    fn tick(&mut self, now: u64, out: &mut Vec<MotionSignal>) {
        self.pass(now);
        if self
            .newest
            .is_some_and(|newest| self.now - newest.min(self.now) >= 2_000)
        {
            self.watch = None;
            self.lose();
        }
        self.end(out);
    }

    fn follow(&mut self, open: Option<u64>, out: &mut Vec<MotionSignal>) {
        if self.phase == Phase::Closed {
            return;
        }
        let known = self.event;
        self.event = open.or(known);
        if open.is_none() {
            out.push(MotionSignal::Inactive(self.last_moving()));
            self.phase = Phase::Closed;
            self.hold_until = None;
            self.past.push(Past::Forgotten);
        } else if known.is_some() && known != open {
            self.pay();
            let end = match self.phase {
                Phase::WaitsCalm(at) => MotionSignal::Inactive(at),
                Phase::WaitsLost(at) => MotionSignal::Lost(at),
                _ => return,
            };
            self.hold_until = matches!(end, MotionSignal::Inactive(_)).then_some(self.now + 5_000);
            self.needs_connected |= matches!(end, MotionSignal::Lost(_));
            out.push(end);
            self.phase = Phase::Closed;
        }
    }
}

/// The rules and the model side by side.
struct Pair {
    rules: MotionRules,
    model: Model,
    now: u64,
    number: u64,
    told: Vec<MotionSignal>,
    counts: BTreeMap<&'static str, usize>,
}

impl Pair {
    fn compare(&mut self, run: impl FnOnce(&mut Self, &mut [Vec<MotionSignal>; 2])) {
        let mut out = [vec![], vec![]];
        run(self, &mut out);
        let [told, expected] = out;
        assert_eq!(told, expected, "at {}", self.now);
        assert!(told.len() <= 2);
        let watch = self
            .model
            .watch
            .unwrap_or(Watch::NotWatching(NotWatching::NoFrames));
        assert_eq!(self.rules.watch(), watch, "at {}", self.now);
        let is_limited = matches!(self.model.phase, Phase::WaitsCalm(_) | Phase::WaitsLost(_));
        assert_eq!(self.rules.is_limited(), is_limited, "at {}", self.now);
        for signal in &told {
            let name = match signal {
                MotionSignal::Active(_) => "active",
                MotionSignal::Inactive(_) => "inactive",
                MotionSignal::Lost(_) => "lost",
                MotionSignal::Connected(_) => "connected",
            };
            *self.counts.entry(name).or_default() += 1;
        }
        *self.counts.entry("limited").or_default() += usize::from(is_limited);
        let is_frozen = watch == Watch::NotWatching(NotWatching::PictureFrozen);
        *self.counts.entry("frozen").or_default() += usize::from(is_frozen);
        self.told.extend(told);
    }

    fn see(&mut self, picture: Picture, step: u64) {
        self.now += step;
        let (at, number) = (at(self.now), self.number);
        self.number += 1;
        self.compare(|pair, [told, expected]| {
            let report = picture.report(number);
            pair.rules.observe(&report, at, Sensitivity::Medium, told);
            pair.model.observe(picture, number, at, expected);
        });
    }

    fn tick(&mut self, wait: u64) {
        self.now += wait;
        self.compare(|pair, [told, expected]| {
            pair.rules.tick(MonoMs::from_millis(pair.now), told);
            pair.model.tick(pair.now, expected);
        });
    }

    fn follow(&mut self, open: Option<u64>) {
        self.compare(|pair, [told, expected]| {
            pair.rules
                .follow(open.map(|id| EventId::new(id).unwrap()), told);
            pair.model.follow(open, expected);
        });
    }
}

fn random_run(dice: &mut Dice, counts: &mut BTreeMap<&'static str, usize>) {
    let mut pair = Pair {
        rules: MotionRules::new(HOLD),
        model: Model::new(),
        now: 0,
        number: 0,
        told: vec![],
        counts: std::mem::take(counts),
    };
    for _ in 0..25 {
        // A stretch in which things go on in one way.
        let share = [2, 10, 30, 60, 95][usize::try_from(dice.roll(5)).unwrap()];
        let spreads = [
            [4_000; 4],
            [100, 100, 100, 4_000],
            [499, 500, 599, 599],
            [499; 4],
        ][usize::try_from(dice.roll(4)).unwrap()];
        let is_stuck = dice.roll(12) == 0;
        let frames = if is_stuck { 330 } else { 1 + dice.roll(70) };
        for _ in 0..frames {
            match dice.roll(400) {
                0 => pair.tick(u64::from(dice.roll(4_000))),
                1 => pair.number += 1,
                2 => pair.follow(None),
                3 | 4 => pair.follow(Some(1 + u64::from(dice.roll(2)))),
                5 => (0..dice.roll(26)).for_each(|_| pair.see(clear(Shot::WarmUp), 200)),
                6 => pair.tick(u64::from(dice.roll(150_000))),
                _ => {}
            }
            let shot = match dice.roll(100) {
                0 => Shot::Step,
                1 | 2 => Shot::FurtherStep,
                n if n < share => Shot::Cells(block(3, 3, 2, 1)),
                _ => STILL,
            };
            let spread = spreads[usize::try_from(dice.roll(4)).unwrap()];
            let is_repeat = is_stuck || dice.roll(9) == 0;
            // Bursts too: several frames that arrive at once.
            let step = [200, 200, 0, 600][usize::try_from(dice.roll(4)).unwrap()];
            pair.see(
                Picture {
                    shot,
                    spread,
                    is_repeat,
                },
                step,
            );
        }
    }
    *counts = pair.counts;
}

#[test]
fn the_rules_do_what_the_table_says() {
    let (mut dice, mut counts) = (Dice::new(847), BTreeMap::new());
    for _ in 0..90 {
        random_run(&mut dice, &mut counts);
    }
    for name in [
        "active",
        "inactive",
        "lost",
        "connected",
        "limited",
        "frozen",
    ] {
        assert!(
            counts.get(name).is_some_and(|n| *n > 100),
            "{name}: {counts:?}"
        );
    }
}

fn any_arrival() -> impl Strategy<Value = Arrival> {
    let edge = prop_oneof![Just(0), Just(u64::MAX), any::<u64>(), 0_u64..10_000];
    (UnixMs::MIN.as_i64()..=UnixMs::MAX.as_i64(), edge).prop_map(|(wall, mono)| Arrival {
        wall: UnixMs::new(wall).unwrap(),
        mono: MonoMs::from_millis(mono),
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    /// Times that go back or to the end, numbers in any order, any hold: no panic,
    /// and starts and ends still take turns.
    #[test]
    fn input_without_sense_is_safe(
        hold in prop_oneof![Just(0), Just(u64::MAX), 0_u64..60_000],
        steps in proptest::collection::vec(
            (0_u8..12, any_arrival(), prop_oneof![Just(u64::MAX), any::<u64>(), 0_u64..3], any::<u16>()),
            0..200,
        ),
    ) {
        let (mut rules, mut out) = (MotionRules::new(DurationMs::from_millis(hold)), vec![]);
        for (kind, at, number, spread) in steps {
            let shot = [Shot::WarmUp, Shot::Step, Shot::FurtherStep, STILL];
            match kind {
                0 => rules.tick(at.mono, &mut out),
                1 => rules.follow(EventId::new(number).ok(), &mut out),
                _ => {
                    let shot = shot.get(usize::from(kind) - 2).copied().unwrap_or_else(moving);
                    let picture = Picture { shot, spread, is_repeat: kind % 2 == 0 };
                    // Mostly in order, or nothing would ever start.
                    let number = if kind < 5 { number } else { rules.next_report.unwrap_or(0) };
                    rules.observe(&picture.report(number), at, Sensitivity::Low, &mut out);
                }
            }
        }
        let mut is_open = false;
        for signal in out {
            match signal {
                MotionSignal::Active(_) => prop_assert!(!std::mem::replace(&mut is_open, true)),
                MotionSignal::Inactive(_) | MotionSignal::Lost(_) => {
                    prop_assert!(std::mem::take(&mut is_open));
                }
                MotionSignal::Connected(_) => prop_assert!(!is_open),
            }
        }
    }
}
