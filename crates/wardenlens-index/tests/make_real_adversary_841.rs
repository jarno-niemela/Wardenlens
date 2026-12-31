//! Adversary tests for "not a false alarm" (#841): the real engine and the real store together, with every order of clicks,
//! verdicts of the judge, writes under way, prunes and crashes that a seed gives. Synthetic data only, times by hand.
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, Event, EventEnd, EventId,
    EventKind, EventParts, EventSource, EventSources, FilterReason, PrunePolicy, RawSignal,
    SignalState, Transition, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};
use wardenlens_index::Index;

const T: i64 = 1_700_000_000_000;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

fn eid(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

fn ms(at: i64) -> UnixMs {
    UnixMs::new(at).unwrap()
}

fn cam() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

fn index() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    (dir, path)
}

/// xorshift64*: the same run for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) % sides
    }
}

struct World {
    path: PathBuf,
    /// `None` only while the process is dead: one process opens it once.
    index: Option<Index>,
    engine: Engine,
    now: u64,
    /// Told to the subscribers and not stored yet.
    queue: VecDeque<Transition>,
    /// Stored as real, and the engine has not heard of it.
    said: VecDeque<Event>,
    /// The verdict each subscriber heard last.
    told: BTreeMap<u64, Verdict>,
    /// The user was told "stored" for these.
    real: BTreeSet<u64>,
    seq: u64,
}

fn engine(first: EventId) -> Engine {
    let policy = EnginePolicy::new(DurationMs::from_secs(1), DurationMs::from_secs(60)).unwrap();
    Engine::new(policy, first)
}

impl World {
    fn new(path: PathBuf) -> Self {
        let index = Some(Index::open(&path).unwrap());
        Self {
            path,
            index,
            engine: engine(eid(1)),
            now: 0,
            queue: VecDeque::new(),
            said: VecDeque::new(),
            told: BTreeMap::new(),
            real: BTreeSet::new(),
            seq: 0,
        }
    }

    fn db(&mut self) -> &mut Index {
        self.index.as_mut().unwrap()
    }

    fn at(&self) -> Arrival {
        Arrival {
            wall: ms(T + i64::try_from(self.now).unwrap()),
            mono: MonoMs::from_millis(self.now),
        }
    }

    fn tell(&mut self, t: &Transition) {
        assert!(t.seq > self.seq, "one order for every subscriber");
        self.seq = t.seq;
        self.told.insert(t.event.id().get(), t.event.verdict());
    }

    fn step(&mut self, input: EngineInput) {
        let mut out = Vec::new();
        self.engine.step(input, &mut out);
        for t in out {
            self.tell(&t);
            self.queue.push_back(t);
        }
    }

    fn signal(&mut self, state: SignalState) {
        let signal = RawSignal::new(
            cam(),
            EventKind::Motion,
            EventSource::Onvif,
            state,
            self.at(),
        );
        self.step(EngineInput::Signal(signal));
    }

    fn judge(&mut self, id: u64, verdict: Verdict) {
        let (camera, at) = (cam(), self.at());
        self.step(EngineInput::Judged {
            id: eid(id),
            camera,
            verdict,
            complete: false,
            at,
        });
    }

    fn write(&mut self, n: usize) {
        let n = n.min(self.queue.len());
        let batch: Vec<Transition> = self.queue.drain(..n).collect();
        self.db().apply_events(&batch).unwrap();
    }

    /// What the service does: not while a write of the event waits.
    fn click(&mut self, id: u64) {
        if self.queue.iter().any(|t| t.event.id() == eid(id)) {
            return;
        }
        if let Some(event) = self.db().make_event_real(eid(id)).unwrap() {
            assert_eq!(event.verdict(), Verdict::Real);
            self.real.insert(id);
            self.said.push_back(event);
        }
    }

    fn hear(&mut self) {
        let Some(event) = self.said.pop_front() else {
            return;
        };
        let mut out = Vec::new();
        let at = self.at();
        let told = self.engine.made_real(event, at, &mut out);
        for t in out {
            self.tell(&t);
            self.queue.push_back(t);
        }
        if let Some(t) = told {
            self.tell(&t);
        }
    }

    fn stored(&mut self, id: u64) -> Option<Verdict> {
        self.db().get_event(eid(id)).unwrap().map(|e| e.verdict())
    }

    fn check(&mut self, what: &str) {
        for id in self.real.clone() {
            assert_eq!(self.stored(id), Some(Verdict::Real), "{what}: event {id}");
        }
    }

    /// Everything on its way arrives: pages and store agree.
    fn settle(&mut self, what: &str) {
        while !self.said.is_empty() {
            self.hear();
        }
        self.write(usize::MAX);
        self.check(what);
        for (id, told) in self.told.clone() {
            if let Some(stored) = self.stored(id) {
                assert_eq!(stored, told, "{what}: event {id}, stored and told");
            }
        }
    }

    /// The process dies: what was queued is lost. The pages connect again and read the list.
    fn crash(&mut self) {
        self.queue.clear();
        self.said.clear();
        self.index = None;
        self.index = Some(Index::open(&self.path).unwrap());
        self.now += 1_000;
        let now = self.at().wall;
        self.db().recover_open_events(now).unwrap();
        self.engine = engine(self.db().next_event_id().unwrap());
        self.seq = 0;
        let ids: Vec<u64> = self.told.keys().copied().collect();
        self.told = ids
            .into_iter()
            .filter_map(|id| Some((id, self.stored(id)?)))
            .collect();
    }
}

fn run(seed: u64) -> (usize, usize) {
    let (_dir, path) = index();
    let mut w = World::new(path);
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let verdicts = [
        USUAL,
        USUAL,
        USUAL,
        Verdict::None,
        Verdict::Pending,
        Verdict::Real,
    ];
    let mut crashes = 0;
    for n in 0..400 {
        let newest = w.told.keys().next_back().copied().unwrap_or(1);
        let some = newest.saturating_sub(dice.roll(6)).max(1);
        match dice.roll(20) {
            0..=2 => {
                w.signal(SignalState::Active);
            }
            3..=5 => {
                w.signal(SignalState::Inactive);
            }
            6..=9 => {
                let (camera, at) = (cam(), w.at());
                w.step(EngineInput::Analysis { camera, at });
                let verdict = *verdicts
                    .get(usize::try_from(dice.roll(6)).unwrap())
                    .unwrap();
                w.judge(some, verdict);
            }
            10..=12 => w.write(usize::try_from(dice.roll(4)).unwrap()),
            13 => w.click(some),
            14 => w.click(1 + dice.roll(newest)),
            15 | 16 => w.hear(),
            17 => {
                let now = w.at().wall;
                w.db().prune_events(&PrunePolicy::default(), now).unwrap();
            }
            18 => {
                // The engine hears within a few seconds, as the service promises.
                while !w.said.is_empty() {
                    w.hear();
                }
                w.now += dice.roll(20_000);
                let at = w.at();
                w.step(EngineInput::Tick(at));
            }
            _ => {
                if dice.roll(12) == 0 {
                    w.crash();
                    crashes += 1;
                }
            }
        }
        w.now += dice.roll(1_500);
        w.check(&format!("seed {seed}, step {n}"));
        if n % 50 == 49 {
            w.settle(&format!("seed {seed}, step {n}"));
        }
    }
    (w.real.len(), crashes)
}

#[test]
fn adv841_in_every_order_a_click_is_for_good_and_pages_and_store_agree() {
    let (mut real, mut crashes) = (0, 0);
    for seed in 1..=8 {
        let (r, c) = run(seed);
        real += r;
        crashes += c;
    }
    assert!(real > 40 && crashes > 1, "weak dice: {real} {crashes}");
}

/// An answer other than the event means that nothing has changed (`ReviewError::Failed`, `Unavailable`; the route says so to
/// the user, and nobody else is told). A row with a damaged column is such a case.
#[test]
fn adv841_an_error_means_that_the_event_was_not_changed() {
    let (_dir, path) = index();
    let mut idx = Index::open(&path).unwrap();
    let event = Event::new(EventParts {
        id: eid(1),
        camera: cam(),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: ms(T),
        end: EventEnd::Closed {
            at: ms(T + 1_000),
            reason: EndReason::Stopped,
        },
        updated_at: ms(T + 1_000),
        verdict: USUAL,
    })
    .unwrap();
    idx.apply_event(&Transition {
        seq: 1,
        change: Change::Closed,
        event,
    })
    .unwrap();
    // The table's CHECK allows this name, a camera id does not.
    let other = rusqlite::Connection::open(&path).unwrap();
    let damage = "UPDATE events SET camera_id = 'Not A Camera' WHERE id = 1";
    assert_eq!(other.execute(damage, []).unwrap(), 1);
    assert!(idx.make_event_real(eid(1)).is_err());
    let verdict: i64 = other
        .query_row("SELECT verdict FROM events WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(verdict, 3, "the call failed, so the event is as it was");
}
