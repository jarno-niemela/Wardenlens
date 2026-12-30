//! Attacks on the rules from cells to events (#847), with the real analyser. Synthetic pictures
//! only.
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use wardenlens_core::events::Arrival;
use wardenlens_core::motion::{
    Activity, FRAME_BYTES, FRAME_HEIGHT, FRAME_WIDTH, Frame, FrameTime, MotionAnalyser,
    MotionRules, MotionSignal, NotWatching, Sensitivity, Watch,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const FRAME_MS: u64 = 200;
/// Frames until the background is known: the warm-up of 25, and a few.
const CALM: usize = 28;
const PIXELS: usize = FRAME_WIDTH * FRAME_HEIGHT;

fn arrival(ms: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(1_700_000_000_000 + i64::try_from(ms).unwrap()).unwrap(),
        mono: MonoMs::from_millis(ms),
    }
}

struct Noise(u32);

impl Noise {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 16) % sides
    }
}

/// A brick wall in colour, `percent` bright, with a lamp that falls off to the right.
fn wall(percent: usize, lamp: usize) -> Vec<u8> {
    let mut bytes = vec![140; FRAME_BYTES];
    for (at, value) in bytes[..PIXELS].iter_mut().enumerate() {
        let (x, y) = (at % FRAME_WIDTH, at / FRAME_WIDTH);
        let level = 80 + (x * 7 + y * 3) % 23 + (x / 40 + y / 30) % 2 * 29;
        let light = lamp * (FRAME_WIDTH - x) / FRAME_WIDTH;
        *value = u8::try_from((level * percent / 100 + light).min(255)).unwrap();
    }
    bytes
}

fn person(bytes: &mut [u8], x: usize, level: u8) {
    for y in 80..170 {
        for x in x..(x + 25).min(FRAME_WIDTH) {
            bytes[y * FRAME_WIDTH + x] = level;
        }
    }
}

struct Camera {
    analyser: MotionAnalyser,
    rules: MotionRules,
    noise: Noise,
    frames: u64,
    signals: Vec<(u64, MotionSignal)>,
}

impl Camera {
    fn new() -> Self {
        Self {
            analyser: MotionAnalyser::new(),
            rules: MotionRules::new(DurationMs::from_secs(5)),
            noise: Noise(7),
            frames: 0,
            signals: vec![],
        }
    }

    /// The next frame. Says whether it was a light step.
    fn see(&mut self, picture: Vec<u8>, is_noisy: bool) -> bool {
        self.see_all(picture, is_noisy, &mut [])
    }

    /// The same for `others` too: rules that hear only some of the reports.
    fn see_all(
        &mut self,
        mut picture: Vec<u8>,
        is_noisy: bool,
        others: &mut [(bool, &mut MotionRules, &mut Vec<MotionSignal>)],
    ) -> bool {
        if is_noisy {
            for value in &mut picture[..PIXELS] {
                let noise = u8::try_from(self.noise.roll(5)).unwrap();
                *value = value.saturating_add(noise).saturating_sub(2);
            }
        }
        let ms = self.frames * FRAME_MS;
        self.frames += 1;
        let time = FrameTime {
            media: DurationMs::from_millis(ms),
            arrival: MonoMs::from_millis(ms),
        };
        let frame = Frame::try_from(picture.as_slice()).unwrap();
        let report = self.analyser.push(frame, time);
        let is_step = matches!(report.activity, Activity::LightStep(_));
        let mut out = vec![];
        self.rules
            .observe(&report, arrival(ms), Sensitivity::Medium, &mut out);
        self.signals
            .extend(out.into_iter().map(|signal| (self.frames, signal)));
        for (is_heard, rules, out) in others {
            if *is_heard {
                rules.observe(&report, arrival(ms), Sensitivity::Medium, out);
            }
        }
        is_step
    }

    /// The time before a test. What new rules say first is forgotten.
    fn calm(&mut self, frames: usize) {
        for _ in 0..frames {
            self.see(wall(100, 0), true);
        }
        self.signals.clear();
    }

    fn first_start(&self) -> Option<u64> {
        let mut starts = self.signals.iter();
        starts
            .find(|(_, signal)| matches!(signal, MotionSignal::Active(_)))
            .map(|(frame, _)| *frame)
    }
}

/// "A start is never dropped", and what was not seen is never told as "nothing moves": whoever reads
/// the reports too slowly and misses one of every few must see an event or that the camera is not
/// watched.
#[test]
fn a_person_is_not_missed_silently_when_some_reports_are_lost() {
    const EVERY: [usize; 5] = [2, 3, 4, 5, 8];
    let mut camera = Camera::new();
    camera.calm(CALM);
    let mut others = EVERY.map(|_| (camera.rules.clone(), vec![]));
    let mut watched = [0; EVERY.len()];
    for step in 0..50 {
        let mut picture = wall(100, 0);
        person(&mut picture, 20 + step * 5, 20);
        let mut hear: Vec<_> = others
            .iter_mut()
            .zip(EVERY)
            .map(|((rules, out), every)| (step % every != 0, rules, out))
            .collect();
        camera.see_all(picture, true, &mut hear);
        for ((rules, _), watched) in others.iter().zip(&mut watched) {
            *watched += u32::from(rules.watch() == Watch::Watching);
        }
    }
    for (((_, signals), every), watched) in others.iter().zip(EVERY).zip(watched) {
        let is_start = |signal: &MotionSignal| matches!(signal, MotionSignal::Active(_));
        assert!(
            signals.iter().any(is_start),
            "one of {every} lost: 10 s of a person, no event, and `Watching` in {watched} frames"
        );
        assert_eq!(watched, 50, "{every}");
    }
}

/// A lamp that toggles every `period` frames, at any speed, does not hide who walks under it.
#[test]
fn a_person_under_a_lamp_of_any_period_has_an_event() {
    for period in [1_usize, 2, 16] {
        let mut camera = Camera::new();
        camera.calm(CALM);
        let mut steps = 0;
        for step in 0..12 {
            let lamp = if (step / period).is_multiple_of(2) {
                120
            } else {
                0
            };
            let mut picture = wall(100, lamp);
            person(&mut picture, 20 + step * 5, 20);
            steps += u32::from(camera.see(picture, true));
        }
        assert!(steps > 0, "{period}: the lamp is no light step");
        let start = camera
            .first_start()
            .map(|frame| frame - u64::try_from(CALM).unwrap());
        assert!(
            start.is_some_and(|frames| frames <= 10),
            "{period}: {start:?}"
        );
    }
}

/// The event of a person ends as lost when the lens is covered or the light goes, at once or slowly,
/// and the state says so.
#[test]
fn a_picture_that_goes_dark_during_an_event_is_lost_and_never_calm() {
    for fade in [1_usize, 20] {
        let mut camera = Camera::new();
        camera.calm(CALM);
        for step in 0..10 {
            let mut picture = wall(100, 0);
            person(&mut picture, 20 + step * 5, 20);
            camera.see(picture, true);
        }
        assert!(camera.first_start().is_some());
        // He walks on until it is dark.
        for step in 0..fade {
            let light = 100 - (step + 1) * 100 / fade;
            let mut picture = wall(light, 0);
            person(
                &mut picture,
                70 + step * 5,
                u8::try_from(20 * light / 100).unwrap(),
            );
            camera.see(picture, true);
        }
        for _ in 0..32 {
            camera.see(wall(0, 0), true);
        }
        let blind = Watch::NotWatching(NotWatching::PicturePlain);
        assert_eq!(camera.rules.watch(), blind, "{fade}");
        let is_calm =
            |(_, signal): &(u64, MotionSignal)| matches!(signal, MotionSignal::Inactive(_));
        assert!(
            !camera.signals.iter().any(is_calm),
            "{fade}: {:?}",
            camera.signals
        );
        let is_lost = |(_, signal): &(u64, MotionSignal)| matches!(signal, MotionSignal::Lost(_));
        assert!(
            camera.signals.iter().any(is_lost),
            "{fade}: {:?}",
            camera.signals
        );
    }
}

/// With the highest contrast there is, the average forgets who stands in a stuck picture within 150
/// frames. Frozen is 300, so an `Inactive` does not meet that state, which is not reached here.
#[test]
fn an_event_in_a_stuck_picture_ends_long_before_it_counts_as_frozen() {
    let mut camera = Camera::new();
    let mut black = vec![140; FRAME_BYTES];
    black[..PIXELS].fill(0);
    for _ in 0..CALM {
        camera.see(black.clone(), true);
    }
    camera.signals.clear();
    let mut stuck = black;
    for x in [0, 60, 120] {
        person(&mut stuck, x, 255);
    }
    let mut frames = 0;
    while camera.signals.len() < 2 {
        frames += 1;
        assert!(frames < 150, "{:?}", camera.signals);
        camera.see(stuck.clone(), false);
    }
    assert!(matches!(
        camera.signals[..],
        [(_, MotionSignal::Active(_)), (_, MotionSignal::Inactive(_))]
    ));
    // Frozen is 300 equal pictures, and in a still picture there is no further end.
    assert_eq!(camera.rules.watch(), Watch::Watching);
}
