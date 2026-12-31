//! What is learned from continuous video, and what keeps it from being learned (#862).
//!
//! Everything is read from what the mask, the judge and the analyser say. No rule is repeated here.

use serde_json::{Value, json};
use wardenlens_core::events::{EnginePolicy, EventId, EventSource, EventSources, OpenTimes};
use wardenlens_core::motion::{
    ANALYSIS_DELAY_MS, Activity, CELLS, Finding, Judgement, Mode, MotionJudge, MotionMask, Passing,
    RaisedBy, Report, Sensitivity, SlotEnd, Untrained,
};
use wardenlens_core::time::{MonoMs, UnixMs};

use super::report::{Tally, share};

const DAY_MS: i64 = 86_400_000;
const FRAMES_PER_HOUR: f64 = 18_000.0;
/// How long the events are that the measurement imagines: a movement of 5 s and the hold time of the engine.
const PROBE_MS: i64 = 10_000;
const FRAME_MS: i64 = 200;
/// A movement goes on over frames that say nothing for up to this long: a damaged picture marks 1 to 2 s, and a warm-up
/// takes 5 s.
const BRIDGED_MS: i64 = 10_000;

pub(super) fn mono(at: i64) -> MonoMs {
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

/// What a frame says about movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    Moving,
    Calm,
    /// It is damaged, or was compared with no background or a new one: something may have moved or not.
    Unknown,
}

/// Movement without a pause as long as the hold time: one event of the camera, if it reports what is seen here.
///
/// A frame that says nothing cuts a movement: it did not end there, but nobody saw it go on. So each length is what was
/// seen at least, and the parts that were cut at their beginning or end are counted.
#[derive(Debug, Default)]
struct Movements {
    /// The first and the last frame that moved.
    running: Option<(i64, i64)>,
    /// It may have begun before what was seen of it.
    is_cut: bool,
    /// The last frame that said nothing.
    unknown: Option<i64>,
    lengths: Tally,
    longest_ms: i64,
    reached_max_open: u32,
    cut: u32,
    bridged: Bridged,
    /// The time of the frame before.
    before: Option<i64>,
}

/// The same movements, taken to go on over short stretches of frames that say nothing.
#[derive(Debug, Default)]
struct Bridged {
    running: Option<(i64, i64)>,
    /// From when on it has been calm. Time that says nothing is not calm.
    calm_from: i64,
    /// The last frame before those that say nothing.
    unknown_from: Option<i64>,
    longest_ms: i64,
}

impl Bridged {
    fn observe(&mut self, at: i64, before: i64, seen: Seen, hold: i64) {
        if seen == Seen::Unknown {
            self.unknown_from.get_or_insert(before);
            return;
        }
        let unknown = self
            .unknown_from
            .take()
            .map_or(0, |from| at.saturating_sub(from));
        self.calm_from = self.calm_from.saturating_add(unknown);
        if unknown > BRIDGED_MS || at.saturating_sub(self.calm_from) > hold {
            self.running = None;
        }
        if seen == Seen::Moving {
            let first = self.running.map_or(at, |(first, _)| first);
            self.running = Some((first, at));
            self.calm_from = at;
            self.longest_ms = self.longest_ms.max(at.saturating_sub(first));
        }
    }
}

/// The engine closes an event so long after the last movement.
pub(super) fn hold_ms() -> i64 {
    i64::try_from(EnginePolicy::default().hold().as_millis()).unwrap_or(i64::MAX)
}

impl Movements {
    /// After the last frame. Nobody knows what comes after it: lost video, or what was filmed after the last file.
    fn end(&mut self) {
        let next = self.before.map_or(0, |at| at.saturating_add(FRAME_MS));
        self.is_cut |= self
            .running
            .is_some_and(|(_, last)| next.saturating_sub(last) <= hold_ms());
        self.finish();
    }

    fn observe(&mut self, at: i64, seen: Seen) {
        let hold = hold_ms();
        let before = self.before.replace(at).unwrap_or(at);
        self.bridged.observe(at, before, seen, hold);
        // Movement that nobody saw can have come right after the frame before.
        let known = if seen == Seen::Unknown {
            at.min(before.saturating_add(FRAME_MS))
        } else {
            at
        };
        if self
            .running
            .is_some_and(|(_, last)| known.saturating_sub(last) > hold)
        {
            self.finish();
        }
        match seen {
            Seen::Moving => {
                if self.running.is_none() {
                    let is_near = |unknown: i64| at.saturating_sub(unknown) <= hold;
                    self.is_cut = self.unknown.is_some_and(is_near);
                }
                self.running = Some((self.running.map_or(at, |(first, _)| first), at));
            }
            Seen::Unknown => {
                self.unknown = Some(at);
                self.is_cut = true;
                self.finish();
            }
            Seen::Calm => {}
        }
    }

    fn finish(&mut self) {
        let Some((first, last)) = self.running.take() else {
            return;
        };
        self.cut = self.cut.saturating_add(self.is_cut.into());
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
            // As if the camera had reported it.
            let raised_by =
                RaisedBy::of(EventSources::of(EventSource::Onvif), Sensitivity::default());
            self.judge
                .open(id, OpenTimes { started, opened }, raised_by, &mut self.out);
            self.running = Some(Running {
                id,
                close: at.saturating_add(PROBE_MS),
                is_closed: false,
                found: Finding::NoEvidence,
            });
        }
        self.judge
            .observe(report, None, mono(at), mask, &mut self.out);
        let running = self.running.as_mut()?;
        for judged in self.out.drain(..) {
            running.found = judged.finding;
        }
        let is_over = running.is_closed
            && mono(at).as_millis()
                >= mono(running.close)
                    .as_millis()
                    .saturating_add(ANALYSIS_DELAY_MS);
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
    /// The running slot has a warm-up in it. A gap, a late frame and damage each start one.
    has_warm_up: bool,
    /// The running slot has a light step in it.
    has_light_step: bool,
    days: Vec<Day>,
    movements: Movements,
    probe: Probe,
    /// The first and the last frame.
    span: Option<(i64, i64)>,
    /// Pictures by mode.
    pictures: [Pictures; 2],
}

/// How near the pictures of a mode came to the limits of ADR 0017 section 3, which were set with synthetic video.
#[derive(Debug, Clone, Copy, Default)]
struct Pictures {
    count: u64,
    plain: u64,
    /// The least and the most colour, in hundredths. Up to 1.00 is infrared, and from 2.00 on is day.
    colour: Option<(u32, u32)>,
}

impl Pictures {
    fn json(self) -> Value {
        let level = |hundredths: u32| f64::from(hundredths) / 100.0;
        let colour = self.colour;
        json!({
            "frames": self.count,
            "plain": self.plain,
            "colour_from": colour.map(|(least, _)| level(least)),
            "colour_to": colour.map(|(_, most)| level(most)),
        })
    }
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
        self.has_warm_up |= report.activity == Activity::WarmingUp;
        self.has_light_step |= matches!(report.activity, Activity::LightStep(_));
        let (kind, seen) = match report.activity {
            _ if is_damaged => ("damaged", Seen::Unknown),
            Activity::WarmingUp => ("warming_up", Seen::Unknown),
            Activity::LightStep(_) => ("light_step", Seen::Unknown),
            Activity::Valid(frame) if frame.is_settling() => ("settling", Seen::Unknown),
            Activity::Valid(frame) if frame.is_wide_change() => ("wide_change", Seen::Moving),
            Activity::Valid(frame) if frame.blobs().is_empty() => ("compared", Seen::Calm),
            Activity::Valid(_) => ("compared", Seen::Moving),
        };
        self.frames.count(kind);
        self.movements.observe(at, seen);
        let is_moving = seen == Seen::Moving;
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

    /// Takes what an undamaged picture looks like.
    pub(super) fn picture(&mut self, report: &Report<'_>, colour: u32) {
        for pictures in self
            .pictures
            .iter_mut()
            .skip(mode_index(report.mode))
            .take(1)
        {
            pictures.count = pictures.count.saturating_add(1);
            pictures.plain = pictures.plain.saturating_add(report.is_plain.into());
            let (least, most) = pictures.colour.unwrap_or((colour, colour));
            pictures.colour = Some((least.min(colour), most.max(colour)));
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
        let has_warm_up = std::mem::take(&mut self.has_warm_up);
        let has_light_step = std::mem::take(&mut self.has_light_step);
        match end.untrained {
            // Both begin with the end of every track, so movement around them is lost, and what follows does not train: 25 frames
            // of a warm-up, 15 after a light step.
            Some(Untrained::TooLittleMotion) if has_warm_up => {
                self.causes.count("too_little_motion_and_warm_up");
            }
            Some(Untrained::TooLittleMotion) if has_light_step => {
                self.causes.count("too_little_motion_and_light_step");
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
        self.movements.end();
        let [day, infrared] = self.slots;
        let [day_pictures, infrared_pictures] = self.pictures.map(Pictures::json);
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
            "pictures": {"day": day_pictures, "infrared": infrared_pictures},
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
                "cut_by_unknown_frames": self.movements.cut,
                "longest_bridged_s": self.movements.bridged.longest_ms / 1000,
            },
            "days": days.collect::<Vec<_>>(),
        })
    }
}

fn hours(frames: f64) -> f64 {
    (frames / FRAMES_PER_HOUR * 100.0).round() / 100.0
}

fn mask_size(mask: &MotionMask) -> Value {
    let size = |mode| json!({"learned": mask.learned(mode).len(), "with_border": mask.area(mode).len(), "of": CELLS});
    json!({"day": size(Mode::Day), "infrared": size(Mode::Infrared)})
}
