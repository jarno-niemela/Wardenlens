//! What is learned from continuous video, and what keeps it from being learned (#862).
//!
//! Everything is read from what the mask, the judge and the analyser say. No rule is repeated here.

use serde_json::{Value, json};
use wardenlens_core::events::{EnginePolicy, EventId, OpenTimes};
use wardenlens_core::motion::{
    Activity, Finding, Judgement, Mode, MotionJudge, MotionMask, Passing, Report, SlotEnd,
    Untrained,
};
use wardenlens_core::time::{MonoMs, UnixMs};

use super::report::{Tally, share};

const DAY_MS: i64 = 86_400_000;
const FRAMES_PER_HOUR: f64 = 18_000.0;
/// How long the events are that the measurement imagines: a movement of 5 s and the hold time of the engine.
const PROBE_MS: i64 = 10_000;
/// The judge waits so long after the close of an event for its last frames (ADR 0017 section 5).
const LAST_FRAMES_MS: i64 = 400;

fn mono(at: i64) -> MonoMs {
    MonoMs::from_millis(u64::try_from(at).unwrap_or(0))
}

const fn cause(untrained: Untrained) -> &'static str {
    match untrained {
        Untrained::TooLittleMotion => "too_little_motion",
        Untrained::ModeChange => "picture_mode",
        Untrained::TooManyTracks => "too_many_tracks",
        Untrained::Passing(by) => passing(by),
        _ => "other",
    }
}

const fn passing(by: Passing) -> &'static str {
    match by {
        Passing::Size => "size",
        Passing::Movement => "centre_movement",
        Passing::Swelling => "swelling",
        Passing::Chain => "chain_movement",
        _ => "other",
    }
}

/// One day (UTC) of the recording.
#[derive(Debug, Default)]
struct Day {
    number: i64,
    valid_frames: u32,
    slots: u32,
    trained: u32,
    mask: Value,
    /// What the judge would have found if the camera had reported each movement.
    probes: Tally,
}

/// Movement without a pause as long as the hold time: one event of the camera, if it reports what is seen here.
#[derive(Debug, Default)]
struct Movements {
    running: Option<(i64, i64)>,
    lengths: Tally,
    longest_ms: i64,
    reached_max_open: u32,
}

impl Movements {
    fn observe(&mut self, at: i64, is_moving: bool) {
        let hold = i64::try_from(EnginePolicy::default().hold().as_millis()).unwrap_or(i64::MAX);
        if self
            .running
            .is_some_and(|(_, last)| at.saturating_sub(last) > hold)
        {
            self.finish();
        }
        if is_moving {
            self.running = Some((self.running.map_or(at, |(first, _)| first), at));
        }
    }

    fn finish(&mut self) {
        let Some((first, last)) = self.running.take() else {
            return;
        };
        let length = last.saturating_sub(first);
        self.lengths.count(match length {
            ..10_000 => "under_10_s",
            10_000..60_000 => "under_1_min",
            60_000..300_000 => "under_5_min",
            300_000..3_600_000 => "under_1_h",
            _ => "1_h_or_more",
        });
        self.longest_ms = self.longest_ms.max(length);
        let max_open = EnginePolicy::default().max_open().as_millis();
        if u64::try_from(length).is_ok_and(|length| length >= max_open) {
            self.reached_max_open = self.reached_max_open.saturating_add(1);
        }
    }
}

/// Judges an imagined event of 10 s again and again, as long as something moves.
#[derive(Debug, Default)]
struct Probe {
    judge: MotionJudge,
    out: Vec<Judgement>,
    count: u64,
    running: Option<Running>,
}

#[derive(Debug, Clone, Copy)]
struct Running {
    id: EventId,
    close: i64,
    is_closed: bool,
    found: Finding,
}

impl Probe {
    /// Returns what was found when an event is over.
    fn observe(
        &mut self,
        (report, at): (&Report<'_>, i64),
        mask: &MotionMask,
        is_moving: bool,
    ) -> Option<Finding> {
        if let Some(running) = &mut self.running {
            if !running.is_closed && at >= running.close {
                running.is_closed = true;
                running.close = at;
                self.judge.close(running.id, mono(at), &mut self.out);
            }
        } else if is_moving {
            self.count = self.count.saturating_add(1);
            let id = EventId::new(self.count).ok()?;
            let (started, opened) = (mono(at), mono(at));
            self.judge
                .open(id, OpenTimes { started, opened }, &mut self.out);
            self.running = Some(Running {
                id,
                close: at.saturating_add(PROBE_MS),
                is_closed: false,
                found: Finding::NoEvidence,
            });
        }
        self.judge.observe(report, mono(at), mask, &mut self.out);
        let running = self.running.as_mut()?;
        for judged in self.out.drain(..) {
            running.found = judged.finding;
        }
        let is_over = running.is_closed && at.saturating_sub(running.close) >= LAST_FRAMES_MS;
        is_over
            .then(|| self.running.take())
            .flatten()
            .map(|running| running.found)
    }
}

/// The measurements of one camera.
#[derive(Debug, Default)]
pub(super) struct Measures {
    frames: Tally,
    /// Slots by mode: seen, trained.
    slots: [(u32, u32); 2],
    causes: Tally,
    /// Slots in which cells moved often enough and did not train, by what kept them; trained slots too.
    blocked: Tally,
    hours: u32,
    hours_with_motion: u32,
    /// Of the running hour.
    has_motion: bool,
    is_damaged: bool,
    days: Vec<Day>,
    movements: Movements,
    probe: Probe,
    /// The first and the last frame.
    span: Option<(i64, i64)>,
}

const fn mode_index(mode: Mode) -> usize {
    match mode {
        Mode::Day => 0,
        Mode::Infrared => 1,
    }
}

impl Measures {
    /// Takes one report, after the mask did.
    pub(super) fn observe(
        &mut self,
        (report, at): (&Report<'_>, i64),
        is_damaged: bool,
        mask: &MotionMask,
        end: Option<SlotEnd>,
    ) {
        self.span = Some((self.span.map_or(at, |(first, _)| first), at));
        self.is_damaged |= is_damaged;
        let (kind, is_moving) = match report.activity {
            _ if is_damaged => ("damaged", false),
            Activity::WarmingUp => ("warming_up", false),
            Activity::LightStep(_) => ("light_step", false),
            Activity::Valid(frame) if frame.is_settling() => ("settling", false),
            Activity::Valid(frame) if frame.is_wide_change() => ("wide_change", true),
            Activity::Valid(frame) => ("compared", !frame.blobs().is_empty()),
        };
        self.frames.count(kind);
        self.movements.observe(at, is_moving);
        let found = self.probe.observe((report, at), mask, is_moving);

        self.turn_page(at);
        let Some(day) = self.days.last_mut() else {
            return;
        };
        if matches!(report.activity, Activity::Valid(_)) {
            day.valid_frames = day.valid_frames.saturating_add(1);
        }
        if let Some(found) = found {
            day.probes.count(found.as_str());
        }
        if let Some(end) = end {
            day.slots = day.slots.saturating_add(1);
            day.trained = day
                .trained
                .saturating_add(u32::from(end.untrained.is_none()));
            day.mask = mask_size(mask);
            self.slot(end);
        }
    }

    /// Starts a new day when the date changes.
    fn turn_page(&mut self, at: i64) {
        let number = at.div_euclid(DAY_MS);
        if self.days.last().is_none_or(|day| day.number != number) {
            let mask = self.days.last().map_or(Value::Null, |day| day.mask.clone());
            self.days.push(Day {
                number,
                mask,
                ..Day::default()
            });
        }
    }

    fn slot(&mut self, end: SlotEnd) {
        for (seen, trained) in self.slots.iter_mut().skip(mode_index(end.mode)).take(1) {
            *seen = seen.saturating_add(1);
            *trained = trained.saturating_add(u32::from(end.untrained.is_none()));
        }
        let is_damaged = std::mem::take(&mut self.is_damaged);
        match end.untrained {
            // Damage ends every track and starts a warm-up, so movement around it is lost.
            Some(Untrained::TooLittleMotion) if is_damaged => {
                self.causes.count("too_little_motion_and_damage");
            }
            Some(untrained) => self.causes.count(cause(untrained)),
            None => {}
        }
        if let Some(blocked) = end.blocked {
            self.blocked.count(passing(blocked.by));
        }
        self.has_motion |= end.hour_cells > 0;
        if end.is_hour_end {
            self.hours = self.hours.saturating_add(1);
            let has_motion = std::mem::take(&mut self.has_motion);
            self.hours_with_motion = self.hours_with_motion.saturating_add(has_motion.into());
        }
    }

    pub(super) fn json(mut self) -> Value {
        self.movements.finish();
        let [day, infrared] = self.slots;
        let slots = |(seen, trained): (u32, u32)| json!({"seen": seen, "trained": trained, "trained_share": share(trained.into(), seen.into())});
        let both = (
            day.0.saturating_add(infrared.0),
            day.1.saturating_add(infrared.1),
        );
        let days = self.days.into_iter().map(|day| {
            let midnight = UnixMs::new(day.number.saturating_mul(DAY_MS)).ok();
            let date = midnight.map(|at| at.to_utc_text().chars().take(10).collect::<String>());
            json!({
                "date": date,
                "analysed_hours": hours(day.valid_frames.into()),
                "slots": day.slots,
                "slots_trained": day.trained,
                "mask_cells_at_the_end": day.mask,
                "imagined_events": day.probes.json(),
            })
        });
        let instant = |at: i64| UnixMs::new(at).ok().map(UnixMs::to_utc_text);
        json!({
            "first_frame": self.span.and_then(|(first, _)| instant(first)),
            "last_frame": self.span.and_then(|(_, last)| instant(last)),
            "frames": self.frames.json(),
            "slots_of_5_min": {
                "all": slots(both),
                "day": slots(day),
                "infrared": slots(infrared),
                "untrained_by_cause": self.causes.json(),
                "places_kept_from_training_by_cause": self.blocked.json(),
            },
            "hours": {"seen": self.hours, "with_motion": self.hours_with_motion},
            "movement_without_a_pause": {
                "lengths": self.movements.lengths.json(),
                "longest_s": self.movements.longest_ms / 1000,
                "as_long_as_max_open": self.movements.reached_max_open,
            },
            "days": days.collect::<Vec<_>>(),
        })
    }
}

fn hours(frames: f64) -> f64 {
    (frames / FRAMES_PER_HOUR * 100.0).round() / 100.0
}

fn mask_size(mask: &MotionMask) -> Value {
    let size = |mode| json!({"learned": mask.learned(mode).len(), "with_border": mask.area(mode).len(), "of": 768});
    json!({"day": size(Mode::Day), "infrared": size(Mode::Infrared)})
}
