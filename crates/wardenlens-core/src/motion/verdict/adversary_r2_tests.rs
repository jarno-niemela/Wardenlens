//! Attacks on the judge together with the real engine, when events wait for a
//! token (#820, round 2).
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeMap;

use super::super::grid::CellSet;
use super::super::mask::scenes::{QUIET, area};
use super::super::scene::{Dice, union};
use super::stage::*;
use super::*;
use crate::camera::CameraId;
use crate::events::{
    Arrival, Change, Engine, EngineInput, EnginePolicy, EventKind, EventSource, RawSignal,
    SignalState, Transition,
};
use crate::time::UnixMs;

const EPOCH: i64 = 1_700_000_000_000;

fn at(ms: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(EPOCH + i64::try_from(ms).unwrap()).unwrap(),
        mono: MonoMs::from_millis(ms),
    }
}

/// One engine for two cameras, each with its own judge.
struct Site {
    engine: Engine,
    cameras: Vec<(CameraId, Stage, usize)>,
    log: Vec<Transition>,
}

impl Site {
    fn new(max_open_s: u64) -> Self {
        let policy = EnginePolicy::new(DurationMs::from_secs(5), DurationMs::from_secs(max_open_s));
        let mask = plant_mask();
        let camera = |name| (CameraId::new(name).unwrap(), Stage::ready(mask.clone()), 0);
        Self {
            engine: Engine::new(policy.unwrap(), id(1)),
            cameras: ["cam-a", "cam-b"].map(camera).into(),
            log: Vec::new(),
        }
    }

    fn now(&self) -> u64 {
        self.cameras[0].1.now
    }

    fn step(&mut self, ms: u64, input: EngineInput) {
        let mut inputs = vec![input];
        while let Some(input) = inputs.pop() {
            let from = self.log.len();
            self.engine.step(input, &mut self.log);
            for transition in &self.log[from..] {
                let event = &transition.event;
                let mut cameras = self.cameras.iter_mut();
                let (name, stage, _) = cameras.find(|c| c.0 == *event.camera()).unwrap();
                match transition.change {
                    Change::Opened => {
                        let times = self.engine.open_times(name, event.id()).unwrap();
                        stage.judge.open(event.id(), times, CAMERA, &mut stage.out);
                    }
                    Change::Closed => {
                        let at = MonoMs::from_millis(ms);
                        stage.judge.close(event.id(), at, &mut stage.out);
                    }
                    _ => {}
                }
            }
            for (name, stage, told) in &mut self.cameras {
                for judgement in &stage.out[*told..] {
                    inputs.insert(
                        0,
                        EngineInput::Judged {
                            id: judgement.event,
                            camera: name.clone(),
                            verdict: judgement.verdict(),
                            complete: false,
                            at: at(ms),
                        },
                    );
                }
                *told = stage.out.len();
            }
        }
    }

    fn signal(&mut self, camera: usize, source: EventSource, state: SignalState, ms: u64) {
        let name = self.cameras[camera].0.clone();
        let signal = RawSignal::new(name, EventKind::Motion, source, state, at(ms));
        self.step(ms, EngineInput::Signal(signal));
    }

    fn lose(&mut self, camera: usize, source: EventSource, ms: u64) {
        let camera = self.cameras[camera].0.clone();
        let at = at(ms);
        self.step(ms, EngineInput::Lost { camera, source, at });
    }

    /// The next frame of both cameras; the engine ticks once a second.
    fn show(&mut self, frames: [CellSet; 2], is_tick: bool) {
        let ms = self.now();
        for (camera, cells) in frames.into_iter().enumerate() {
            self.cameras[camera].1.play(&[cells]);
            let name = self.cameras[camera].0.clone();
            self.step(
                ms,
                EngineInput::Analysis {
                    camera: name,
                    at: at(ms),
                },
            );
        }
        if is_tick {
            self.step(ms, EngineInput::Tick(at(ms)));
        }
    }

    fn is_latched(&self, camera: usize) -> bool {
        let mut latched = self.engine.latched();
        latched.any(|(name, ..)| *name == self.cameras[camera].0)
    }

    /// The final state of the events of a camera: start, end, verdict.
    fn events(&self, camera: usize) -> Vec<(u64, u64, Verdict)> {
        let mut last = BTreeMap::new();
        for transition in &self.log {
            let event = &transition.event;
            if *event.camera() == self.cameras[camera].0 {
                let ms = |wall: UnixMs| u64::try_from(wall.as_i64() - EPOCH).unwrap();
                let end = event.ended_at().map_or(u64::MAX, ms);
                last.insert(event.id(), (ms(event.started_at()), end, event.verdict()));
            }
        }
        last.into_values().collect()
    }
}

fn person(k: usize) -> CellSet {
    area(20.0 + f64::from(u32::try_from(k).unwrap()) / 3.0, 5.0, 2, 4)
}

const SOURCES: [EventSource; 2] = [EventSource::Cgi, EventSource::Onvif];

/// Random signals of two sources on two cameras, wind all the time, and people
/// who walk for 0.6 s and more and whom the camera reports. Whatever the engine
/// makes of the signals: the event that covers a person is shown.
/// Returns people, people whose event waited, and events that were filtered.
fn random_site(seed: u32, max_open_s: u64) -> (usize, usize, usize) {
    let mut dice = Dice::new(seed);
    let mut site = Site::new(max_open_s);
    let mut people = Vec::new();
    let mut walks = [(0_usize, 0_usize); 2];
    let busy = 4 + dice.roll(20);
    let rare = 60 + dice.roll(400);
    // What a frame shows is up to 0.4 s older than its arrival.
    let delay = usize::try_from(dice.roll(3)).unwrap();
    let mut scene = [vec![QUIET; delay], vec![QUIET; delay]];
    for k in 0..1500_usize {
        for camera in 0..2 {
            let ms = site.now() + u64::from(dice.roll(200));
            let ms = if camera == 0 {
                site.now()
            } else {
                ms.min(site.now() + 1)
            };
            let source = SOURCES[usize::try_from(dice.roll(2)).unwrap()];
            if k < 1250 && dice.roll(busy) == 0 {
                match dice.roll(16) {
                    0..=2 => site.signal(camera, source, SignalState::Pulse, ms),
                    3 => site.signal(camera, source, SignalState::Active, ms),
                    4..=5 => site.signal(camera, source, SignalState::Inactive, ms),
                    6..=7 => site.lose(camera, source, ms),
                    _ => {
                        site.signal(camera, source, SignalState::Active, ms);
                        for source in SOURCES {
                            site.lose(camera, source, ms);
                        }
                    }
                }
            }
            if k < 1250 && walks[camera].0 == 0 && dice.roll(rare) == 0 {
                walks[camera] = (3 + usize::try_from(dice.roll(10)).unwrap(), 0);
                let is_heard = !site.is_latched(camera);
                if is_heard {
                    people.push((camera, ms));
                }
                if dice.roll(2) == 0 {
                    site.signal(camera, source, SignalState::Active, ms);
                    site.lose(camera, source, ms);
                } else {
                    site.signal(camera, source, SignalState::Pulse, ms);
                }
            }
            let (left, step) = walks[camera];
            let mut cells = area(
                5.0 + f64::from(u32::try_from(k / 2 % 2).unwrap()),
                10.0,
                3,
                3,
            );
            if left > 0 {
                cells = union(&[cells, person(step)]);
                walks[camera] = (left - 1, step + 1);
            }
            scene[camera].push(cells);
        }
        site.show([scene[0][k], scene[1][k]], k % 5 == 0);
    }
    for &(camera, ms) in &people {
        let events = site.events(camera);
        let covers = |e: &&(u64, u64, Verdict)| e.0 <= ms && ms <= e.1;
        let found: Vec<_> = events.iter().filter(covers).collect();
        assert!(
            !found.is_empty(),
            "seed {seed}: no event at {ms}: {events:?}"
        );
        assert!(
            found.iter().any(|e| e.2 == REAL || e.2 == NONE),
            "seed {seed}, delay {delay}: a person at {ms} is hidden: {found:?}"
        );
    }
    assert_eq!(site.engine.counters().kept_evicted, 0);
    let all = (0..2).flat_map(|camera| site.events(camera));
    let filtered = all.filter(|e| e.2 == USUAL).count();
    (
        people.len(),
        usize::try_from(site.engine.counters().pending_opens).unwrap(),
        filtered,
    )
}

#[test]
fn whoever_the_camera_reports_is_shown_whatever_waits_and_ends() {
    let mut sum = (0, 0, 0);
    for seed in 0..10 {
        let max_open = if seed % 2 == 0 { 60 } else { 600 };
        let (people, waited, filtered) = random_site(seed, max_open);
        sum = (sum.0 + people, sum.1 + waited, sum.2 + filtered);
    }
    assert!(sum.0 > 50 && sum.1 > 50 && sum.2 > 50, "{sum:?}");
}

/// Four events wait, the last for nearly 40 s, and one person comes in each of
/// them in turn. That event is real; one that ended before he came is filtered.
#[test]
fn of_four_waiting_events_the_one_with_the_person_is_shown() {
    for guest in 0..5_usize {
        let mut site = Site::new(600);
        let mut k = 0;
        let mut play = |site: &mut Site, frames: usize, person_from: Option<usize>| {
            for n in 0..frames {
                let mut cells = area(
                    5.0 + f64::from(u32::try_from(k / 2 % 2).unwrap()),
                    10.0,
                    3,
                    3,
                );
                if person_from.is_some_and(|from| (from..from + 4).contains(&n)) {
                    cells = union(&[cells, person(n)]);
                }
                site.show([cells; 2], n % 5 == 0);
                k += 1;
            }
        };
        play(&mut site, 20, None);
        // A lost source ends an event at once, so 10 tokens go in 2 s.
        for _ in 0..10 {
            let now = site.now();
            site.signal(0, SOURCES[0], SignalState::Pulse, now);
            site.lose(0, SOURCES[0], now);
            site.signal(0, SOURCES[0], SignalState::Inactive, now);
            play(&mut site, 26, None);
            if site.engine.counters().pending_opens > 0 {
                break;
            }
        }
        while site.engine.counters().pending_opens == 0 {
            let now = site.now();
            site.signal(0, SOURCES[0], SignalState::Active, now);
            site.lose(0, SOURCES[0], now);
        }
        // The first one waits already. Its frames, then the next three.
        play(&mut site, 26, (guest == 0).then_some(0));
        for n in 1..5 {
            let now = site.now();
            site.signal(0, SOURCES[0], SignalState::Active, now);
            site.lose(0, SOURCES[0], now);
            play(&mut site, 5, (guest == n).then_some(0));
        }
        play(&mut site, 300, None);
        let events = site.events(0);
        assert!(events.iter().any(|e| e.2 == REAL), "guest {guest}");
    }
}

/// A cloth that never rests: long after somebody went through, usual motion is
/// usual again.
#[test]
fn a_cloth_that_never_rests_is_filtered_again_after_somebody_went_through() {
    let mut stage = Stage::ready(plant_mask());
    let walker = |k: usize| match k {
        0..64 => area(f64::from(u32::try_from(k).unwrap()) / 2.0, 10.0, 2, 4),
        _ => QUIET,
    };
    stage.play(&plant(200));
    stage.open(1);
    stage.play(&plant(20));
    stage.close(1);
    stage.play(&plant(20));
    assert_eq!(stage.verdict(1), USUAL);
    stage.play(&plant_and(64, walker));
    let mut verdicts = Vec::new();
    for event in 2..8 {
        stage.play(&plant(1500)); // 5 minutes
        stage.open(event);
        stage.play(&plant(20));
        stage.close(event);
        stage.play(&plant(20));
        verdicts.push(stage.last(event));
    }
    assert_eq!(verdicts, vec![Some(Finding::UsualMotion); 6]);
}

/// After somebody went through a cloth that never rests, the camera reports the
/// wind for longer than an event may be, and then somebody else comes.
#[test]
fn a_second_person_in_wind_that_never_stops_has_an_event() {
    for has_first in [false, true] {
        let mut site = Site::new(60);
        let mut k = 0;
        let mut play = |site: &mut Site, frames: usize, walker: i32| {
            for n in 0..frames {
                let n = f64::from(u32::try_from(n).unwrap());
                let mut cells = area(
                    5.0 + f64::from(u32::try_from(k / 2 % 2).unwrap()),
                    10.0,
                    3,
                    3,
                );
                if walker > 0 {
                    cells = union(&[cells, area(n / 2.0, 10.0, 2, 4)]);
                }
                site.show([cells; 2], true);
                k += 1;
            }
        };
        play(&mut site, 30, 0);
        let now = site.now();
        site.signal(0, SOURCES[0], SignalState::Pulse, now);
        play(&mut site, 64, i32::from(has_first));
        play(&mut site, 100, 0);
        let now = site.now();
        site.signal(0, SOURCES[0], SignalState::Active, now);
        play(&mut site, 450, 0); // 90 s
        let second = site.now();
        play(&mut site, 64, 1);
        play(&mut site, 50, 0);
        let events = site.events(0);
        let is_shown =
            |e: &(u64, u64, Verdict)| e.0 <= second + 12_800 && second <= e.1 && e.2 != USUAL;
        assert!(
            events.iter().any(is_shown),
            "after a first one: {has_first}"
        );
    }
}
