//! Attacks on "whatever goes wrong, the event is shown": seeded runs against a plain model, and the worst moments one by one.

use std::collections::BTreeMap;

use super::*;

/// A small generator, so that every run is the same.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }
}

/// What a camera sends in one frame.
enum Next {
    Nothing,
    WarmUp,
    Picture(Shot),
}

/// One camera of a run by chance, and what the model knows of its frames.
#[derive(Default)]
struct Chance {
    stall: u64,
    warm: u64,
    person: u64,
    active: bool,
    /// In so many frames the camera says twice that the motion is over.
    stops_in: u64,
    /// In so many frames somebody comes four times, and the video stalls once.
    trouble_in: u64,
    /// When each frame arrived, and whether it speaks against hiding (a person or a warm-up).
    seen: Vec<(i64, bool)>,
}

impl Chance {
    /// Why an event that was active from `start` and whose close was heard at `heard`, up to a frame late, must be shown.
    fn objection(&self, start: i64, heard: i64) -> Option<String> {
        // One frame less than the 15 of the look-back.
        let of_event = |at: i64| at >= start - 2_700 && at <= heard - 210;
        if let Some((at, _)) = self.seen.iter().find(|(at, bad)| *bad && of_event(*at)) {
            return Some(format!("person or warm-up at {at}"));
        }
        let newest = self.seen.iter().rev().find(|(at, _)| *at <= heard);
        if newest.is_none_or(|(at, _)| heard - at > 2_250) {
            return Some("no fresh frame at the close".into());
        }
        None
    }

    /// The next signal of the camera, if there is one.
    fn signal(&mut self, dice: &mut Dice) -> Option<SignalState> {
        match dice.roll(if self.active { self.stops_in } else { 60 }) {
            0 | 1 => {
                self.active = !self.active;
                Some(if self.active {
                    SignalState::Active
                } else {
                    SignalState::Inactive
                })
            }
            2 if !self.active => Some(SignalState::Pulse),
            _ => None,
        }
    }

    /// The next frame: nothing in a stall, and a warm-up after it.
    fn frame(&mut self, dice: &mut Dice, both: &Shot, at: i64) -> Next {
        match dice.roll(self.trouble_in) {
            0..=3 => self.person = 1 + dice.roll(8),
            4 => (self.stall, self.warm) = (6 + dice.roll(40), 25),
            _ => {}
        }
        if self.stall > 0 {
            self.stall -= 1;
            return Next::Nothing;
        }
        if self.warm > 0 {
            self.warm -= 1;
            self.seen.push((at, true));
            return Next::WarmUp;
        }
        let is_there = self.person > 0;
        self.person = self.person.saturating_sub(1);
        self.seen.push((at, is_there));
        let things = 1 + usize::from(is_there);
        Next::Picture(both.iter().take(things).copied().collect())
    }
}

/// Two cameras with frames, stalls, people and signals by chance. An event that ends as filtered has nothing in its time
/// that the model objects to; no closed event comes back; the socket and the store agree.
#[tokio::test(start_paused = true)]
async fn no_run_by_chance_hides_what_the_model_objects_to() {
    const CAMERAS: [&str; 2] = ["cam-a", "cam-b"];
    let (mut hidden, mut shown, mut waited, mut followed) = (0, 0, 0, 0);
    // One seed for each hold: 5 s, 0 and 1 s. In 9 and 10 filtered events had to wait for their turn (3 and 2), and in all
    // three some ended at their maximum (3, 2 and 3).
    for seed in 8..=10_u64 {
        let mut dice = Dice(seed);
        let hold = [0, 1, 5][usize::try_from(seed % 3).unwrap()];
        let policy =
            EnginePolicy::new(DurationMs::from_secs(hold), DurationMs::from_secs(60)).unwrap();
        let mut world = World::with(&CAMERAS.map(|id| (id, learned())), policy).await;
        for _ in 0..20 {
            world.show(0, Some(&Shot::new()));
            world.show(1, Some(&Shot::new()));
            world.nothing(200).await;
        }
        // The second camera reports so long that its events reach their maximum.
        let mut cameras = [(40, 400), (600, 4_000)].map(|(stops_in, trouble_in)| Chance {
            stops_in,
            trouble_in,
            ..Chance::default()
        });
        // The latest word on each event, and when its close was heard.
        let mut last = BTreeMap::<u64, Told>::new();
        let mut closed = BTreeMap::new();
        // At the end everything rests, so that all events close and no verdict is open any more.
        for (k, both) in plant_and_person(1_850).iter().enumerate() {
            for (n, camera) in cameras.iter_mut().enumerate() {
                let state = if k < 1_600 {
                    camera.signal(&mut dice)
                } else {
                    (k == 1_600).then_some(SignalState::Inactive)
                };
                if let Some(state) = state {
                    world.signal(CAMERAS[n], EventKind::Motion, state);
                }
                let at = i64::try_from(world.mono.now().as_millis() - DELAY).unwrap();
                match camera.frame(&mut dice, both, at) {
                    Next::Nothing => {}
                    Next::WarmUp => world.show(n, None),
                    Next::Picture(shot) => world.show(n, Some(&shot)),
                }
            }
            world.nothing(200).await;
            for t in world.told().await {
                let now = i64::try_from(world.mono.now().as_millis()).unwrap();
                if t.0 == "closed" {
                    assert_eq!(closed.insert(t.1, now), None, "seed {seed}: closed twice");
                }
                if let Some(before) = last.insert(t.1, t.clone()) {
                    assert!(before.3 || !t.3, "seed {seed}: {t:?} after {before:?}");
                    assert_ne!(t.0, "opened", "seed {seed}");
                }
            }
        }
        for (id, t) in last {
            let row = world.stored(id).await;
            assert!(!t.3 && !row.is_open(), "seed {seed}: {t:?}");
            assert_eq!(row.verdict().filter_reason().is_some(), t.2 == USUAL);
            if t.2 != USUAL {
                shown += 1;
                continue;
            }
            hidden += 1;
            let start = row.started_at().as_i64() - T0;
            let end = row.ended_at().unwrap().as_i64() - T0;
            waited += u32::from(closed[&id] - end > 6_000);
            let camera = CAMERAS.iter().position(|c| *c == row.camera().as_str());
            let objection = cameras[camera.unwrap()].objection(start, closed[&id]);
            let why = row.end_reason();
            followed += u32::from(why == Some(wardenlens_core::events::EndReason::MaxDuration));
            assert_eq!(
                objection, None,
                "seed {seed}, event {id}: {start} to {end}, {why:?}"
            );
        }
    }
    let counts = (hidden, shown, waited, followed);
    assert!(
        hidden >= 30 && shown >= 30 && waited >= 1 && followed >= 1,
        "{counts:?}"
    );
}

/// Somebody is there for three frames at every possible place around the maximum of a filtered event: the event that ends
/// or the one that follows is shown.
#[tokio::test(start_paused = true)]
async fn nobody_slips_between_a_filtered_event_and_the_next_one() {
    for before in 0..=12 {
        let mut world = World::with(&[("cam-a", learned())], a_minute()).await;
        world.play(&quiet(20)).await;
        world.starts();
        world.play(&plant(300 - before)).await;
        assert_eq!(world.told().await.last().unwrap().2, USUAL, "{before}");
        world.play(&plant_and_person(3)).await;
        world.play(&plant(40)).await;
        let last: BTreeMap<_, _> = world.told().await.into_iter().map(|t| (t.1, t.2)).collect();
        assert!(last.values().any(|v| v != USUAL), "{before}: {last:?}");
        // A filtered event is followed by the next one, whatever becomes of either.
        assert!(
            last[&1] != USUAL || last.contains_key(&2),
            "{before}: {last:?}"
        );
    }
}

/// The queue to the engine is full of the messages of others when somebody appears. The word on him is not lost.
#[tokio::test(start_paused = true)]
async fn a_full_queue_does_not_lose_the_word_that_shows_an_event() {
    let mut world = World::new().await;
    world.starts();
    world.play(&plant(10)).await;
    assert_eq!(world.told().await.last().unwrap().2, USUAL);
    let engine = world.service.judges().clone();
    for shot in plant_and_person(4) {
        let mut sent = 0;
        let (camera, frame) = (cam("cam-x"), world.mono.now());
        while engine
            .try_send(FromJudge::Analysed {
                camera: camera.clone(),
                frame,
            })
            .is_ok()
        {
            sent += 1;
        }
        assert_eq!(sent, 256);
        world.show(0, Some(&shot));
        world.nothing(200).await;
    }
    assert_eq!(
        world.told().await.last(),
        Some(&told("updated", 1, "real", true))
    );
}

/// The intake is flooded by another camera while somebody appears: his event is shown, and a new event is not late.
#[tokio::test(start_paused = true)]
async fn a_flood_of_signals_neither_hides_nor_delays() {
    let mut world = World::new().await;
    world.starts();
    world.play(&plant(10)).await;
    world.told().await;
    for shot in plant_and_person(4) {
        for _ in 0..3_000 {
            world.signal("cam-x", EventKind::Vehicle, SignalState::Pulse);
        }
        world.show(0, Some(&shot));
        world.nothing(200).await;
    }
    let sent = Instant::now();
    world.signal("cam-a", EventKind::Person, SignalState::Active);
    loop {
        let message = world.heard.recv().await.unwrap();
        if message["event"]["kind"] == "person" {
            break;
        }
    }
    assert!(sent.elapsed() < Duration::from_millis(500));
    assert_eq!(world.stored(1).await.verdict().as_str(), "real");
}

/// The judge ends in the middle of a filtered event, with its analysis or by force. The event is shown, and the next
/// ones never wait for a verdict.
#[tokio::test(start_paused = true)]
async fn a_judge_that_ends_leaves_nothing_hidden() {
    for by_force in [false, true] {
        let mut world = World::new().await;
        world.starts();
        world.play(&plant(10)).await;
        assert_eq!(world.told().await.last().unwrap().2, USUAL);
        if by_force {
            world.judges.tasks[0].1.abort();
        } else {
            world.cameras[0].reports = None;
        }
        world.nothing(5_100).await;
        assert_eq!(world.told().await, [told("updated", 1, "none", true)]);
        world.stops();
        world.nothing(6_000).await;
        world.starts();
        world.nothing(100).await;
        let next = [
            told("closed", 1, "none", false),
            told("opened", 2, "none", true),
        ];
        assert_eq!(world.told().await, next, "{by_force}");
        assert_eq!(world.stored(1).await.verdict().as_str(), "none");
    }
}
