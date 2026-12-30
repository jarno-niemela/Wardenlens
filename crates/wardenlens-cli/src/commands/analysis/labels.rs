//! The label file: what a person saw in each event. It has the form of `labels.json` in `spikes/video-analysis`.
//!
//! A report shows the camera names and event ids of it, so both are taken from the pass-list of the file list.

use std::collections::HashSet;

use serde_json::Value;
use wardenlens_core::time::UnixMs;

use super::event::EventTime;
use super::input::{InputError, is_name};
use super::measure::hold_ms;

/// What a person saw in an event (ADR 0017 section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Labelled {
    /// `None` when the entry names no usable camera.
    pub(super) camera: Option<String>,
    pub(super) id: String,
    /// The label and the times, or what is wrong with the entry.
    pub(super) event: Result<(Label, EventTime), &'static str>,
}

/// Every entry of the array gives one event, a wrong one too, so that it is counted.
pub(super) fn labels(bytes: &[u8]) -> Result<Vec<Labelled>, InputError> {
    let Ok(Value::Array(entries)) = serde_json::from_slice(bytes) else {
        return Err(InputError::NotLabels);
    };
    let mut known = HashSet::new();
    let events = (1_usize..).zip(&entries).map(|(number, entry)| {
        let mut event = labelled(number, entry);
        if !known.insert((event.camera.clone(), event.id.clone())) {
            event.event = Err("duplicate_event");
        }
        event
    });
    Ok(events.collect())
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
    // An event that was still open has no end: it is judged like a short one.
    let end = match entry.get("end_ms") {
        None | Some(Value::Null) => time("start_ms"),
        Some(_) => time("end_ms"),
    };
    let event = match (label, time("start_ms"), end) {
        _ if camera.is_none() => Err("bad_camera"),
        (None, ..) => Err("bad_label"),
        (Some(label), Some(start), Some(end)) if start <= end => {
            let close = end.saturating_add(hold_ms());
            Ok((label, EventTime { start, close }))
        }
        _ => Err("bad_time"),
    };
    Labelled { camera, id, event }
}
