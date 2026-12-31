//! The label file: what a person saw in each event. It has the form of `labels.json` in `spikes/video-analysis`.
//!
//! A report shows the camera names and event ids of it, so both are taken from the pass-list of the file list.

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use wardenlens_core::events::MAX_EVENT_DURATION_MS;
use wardenlens_core::time::UnixMs;

use super::event::EventTime;
use super::input::{InputError, is_name};
use super::measure::hold_ms;

/// Years of events. The entries of the 64 MB that a file may have would need some GB.
const MOST_ENTRIES: usize = 100_000;

/// What a person saw in an event (ADR 0017 section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Label {
    Real,
    Wind,
    Streak,
    ClothAndStreak,
    Nothing,
    Light,
}

impl Label {
    pub(super) const ALL: [Self; 6] = [
        Self::Real,
        Self::Wind,
        Self::Streak,
        Self::ClothAndStreak,
        Self::Nothing,
        Self::Light,
    ];

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::Wind => "wind",
            Self::Streak => "streak",
            Self::ClothAndStreak => "cloth+streak",
            Self::Nothing => "nothing",
            Self::Light => "light",
        }
    }
}

/// An entry of the file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Labelled {
    /// `None` when the entry names no usable camera.
    pub(super) camera: Option<String>,
    pub(super) id: String,
    /// Kept when something else is wrong with the entry, so that no real event is left out of the sums.
    pub(super) label: Option<Label>,
    /// The times, or what is wrong with the entry. With times it has a label.
    pub(super) event: Result<EventTime, &'static str>,
}

/// Every entry of the array gives one event, a wrong one too, so that it is counted. If two entries say different things of one event,
/// nobody knows which is right, so none of them is.
pub(super) fn labels(bytes: &[u8]) -> Result<Vec<Labelled>, InputError> {
    let mut events = entries(bytes).ok_or(InputError::NotLabels)?;

    // How many different things the entries say of each event. A repeated entry is counted once, with the first one.
    let (mut seen, mut known) = (HashSet::new(), HashMap::new());
    let key = |event: &Labelled| Some((event.camera.clone()?, event.id.clone()));
    for event in &mut events {
        let Some(key) = key(event) else {
            continue;
        };
        if seen.insert(event.clone()) {
            let different = known.entry(key).or_insert(0_usize);
            *different = different.saturating_add(1);
        } else {
            (event.label, event.event) = (None, Err("duplicate_event"));
        }
    }
    for event in &mut events {
        let different = key(event).and_then(|key| known.get(&key));
        if different.is_some_and(|different| *different > 1)
            && event.event != Err("duplicate_event")
        {
            event.event = Err("contradiction");
        }
    }
    Ok(events)
}

/// Takes the entries one by one, since all of them as one JSON value could take some GB. `None` if it is no array, or a too long one.
fn entries(bytes: &[u8]) -> Option<Vec<Labelled>> {
    let mut rest = bytes.trim_ascii().strip_prefix(b"[")?;
    let mut events = Vec::new();
    if rest.trim_ascii_start() == b"]" {
        return Some(events);
    }
    loop {
        let mut values = serde_json::Deserializer::from_slice(rest).into_iter::<Value>();
        let entry = values.next()?.ok()?;
        if events.len() >= MOST_ENTRIES {
            return None;
        }
        events.push(labelled(events.len().saturating_add(1), &entry));
        rest = match rest.get(values.byte_offset()..)?.trim_ascii_start() {
            [b',', more @ ..] => more,
            [b']'] => return Some(events),
            _ => return None,
        };
    }
}

fn labelled(number: usize, entry: &Value) -> Labelled {
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let time = |key: &str| {
        let ms = entry.get(key).and_then(Value::as_i64)?;
        UnixMs::new(ms).ok().map(UnixMs::as_i64)
    };
    let id = match entry.get("event") {
        Some(Value::Number(id)) if id.is_u64() => id.to_string(),
        Some(Value::String(id)) if is_name(id) => id.clone(),
        // No name has a `#`.
        _ => format!("#{number}"),
    };
    let camera = text("cam").filter(|name| is_name(name)).map(str::to_owned);
    let label = text("label").and_then(|t| Label::ALL.into_iter().find(|l| l.as_str() == t));
    let has_end = entry.get("end_ms").is_some_and(|end| !end.is_null());
    let event = match (time("start_ms"), time("end_ms")) {
        _ if camera.is_none() => Err("bad_camera"),
        _ if label.is_none() => Err("bad_label"),
        // How long it was is not known, and what comes late in it can be what makes it real.
        (Some(_), None) if !has_end => Err("no_end"),
        // The service has no longer event, and a wrong end would keep all video up to it from a mask.
        (Some(start), Some(end))
            if (0..=MAX_EVENT_DURATION_MS).contains(&end.saturating_sub(start)) =>
        {
            let close = end.saturating_add(hold_ms());
            Ok(EventTime { start, close })
        }
        _ => Err("bad_time"),
    };
    Labelled {
        camera,
        id,
        label,
        event,
    }
}
