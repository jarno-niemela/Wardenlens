//! `wardenlens analysis replay`: labelled events against the judge, by the protocol of ADR 0017 section 10.
//!
//! One pass over all files of a camera teaches a mask for each half of its labelled events, which does not see that half.
//! Then each event is judged with a mask that saw nothing near it, by [`event::judge`]. Masks can be written to a
//! file and read back, so that learning and judging can be two runs.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Map, Value, json};
use wardenlens_decode::DecoderCommand;

use super::RunError;
use super::event::{self, EventTime};
use super::input::{CameraFiles, read};
use super::labels::{self, Label, Labelled};
use super::mask_file;
use super::player::Player;
use super::score::{Fate, Outcome, Score};
use super::taught::{Lessons, Taught};
use crate::args::ReplayArgs;

/// Everything the user named, read before the run starts.
pub(super) struct Plan {
    cameras: Vec<CameraFiles>,
    labels: Option<Vec<Labelled>>,
    /// The masks to judge with; without them they are learned.
    given: Option<Vec<(String, Taught)>>,
    out: Option<NewFile>,
}

/// The file for the masks. It is removed again unless the run came to its end, so that the same command works again.
struct NewFile {
    file: File,
    path: PathBuf,
    is_done: bool,
}

impl NewFile {
    fn create(path: &Path, cameras: &[CameraFiles]) -> Result<Self, RunError> {
        Ok(Self {
            file: mask_file::create(path, cameras)?,
            path: path.to_owned(),
            is_done: false,
        })
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if !self.is_done {
            // The run has failed and says why; what is left over is only in the way.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Plan {
    pub(super) fn new(args: &ReplayArgs, mut cameras: Vec<CameraFiles>) -> Result<Self, RunError> {
        let labels = args.labels.as_ref();
        let labels = labels.map(|path| labels::labels(&read(path, "the labels")?));
        let labels = labels.transpose()?;
        let given = args.masks.as_ref();
        let given = given.map(|path| mask_file::load(path)).transpose()?;
        let out = args.save_masks.as_ref();
        let out = out
            .map(|path| NewFile::create(path, &cameras))
            .transpose()?;
        // The events of a camera without files are counted too.
        for name in labels
            .iter()
            .flatten()
            .filter_map(|entry| entry.camera.as_ref())
        {
            if !cameras.iter().any(|camera| camera.name == *name) {
                cameras.push(CameraFiles {
                    name: name.clone(),
                    segments: Vec::new(),
                });
            }
        }
        Ok(Self {
            cameras,
            labels,
            given,
            out,
        })
    }
}

/// A labelled event that can be judged.
struct Event {
    id: String,
    label: Label,
    time: EventTime,
}

/// Sorts out the entries that name no event.
fn events<'a>(entries: impl Iterator<Item = &'a Labelled>) -> (Vec<Event>, Vec<Outcome>) {
    let (mut events, mut wrong) = (Vec::new(), Vec::new());
    for entry in entries {
        let id = entry.id.clone();
        match entry.event {
            Ok((label, time)) => events.push(Event { id, label, time }),
            Err(why) => wrong.push(Outcome {
                id,
                label: None,
                fate: Fate::Unjudged(why),
            }),
        }
    }
    events.sort_by_key(|event| event.time.start);
    (events, wrong)
}

pub(super) async fn replay(
    mut plan: Plan,
    command: DecoderCommand,
    stop: Arc<AtomicBool>,
) -> Result<Value, RunError> {
    let mut player = Player::new(command, stop);
    let (mut reports, mut total) = (Vec::new(), Score::default());
    let labels = plan.labels.as_deref().unwrap_or_default();
    for camera in &plan.cameras {
        let own = |entry: &&Labelled| entry.camera.as_ref() == Some(&camera.name);
        let (events, mut outcomes) = events(labels.iter().filter(own));
        let mut report = Map::new();
        report.insert("camera".to_owned(), camera.name.as_str().into());
        report.insert("files".to_owned(), camera.segments.len().into());
        let masks = if let Some(given) = &plan.given {
            let own = given.iter().filter(|(name, _)| *name == camera.name);
            own.map(|(_, taught)| taught.clone()).collect()
        } else {
            let times: Vec<_> = events.iter().map(|event| event.time).collect();
            let mut lessons = Lessons::new(&times, plan.out.is_some());
            if !lessons.is_empty() {
                let files = camera.segments.clone();
                let lesson = player.play(&camera.name, files, None, |shown| {
                    lessons.observe(shown.report, shown.at);
                });
                report.insert("learning".to_owned(), Box::pin(lesson).await?.json());
            }
            lessons.into_masks()
        };
        report.insert("masks".to_owned(), masks.iter().map(size).collect());
        if let Some(out) = &mut plan.out {
            mask_file::append(&mut out.file, &camera.name, &masks)?;
        }
        for event in events {
            let fate = fate(&mut player, camera, &masks, event.time).await?;
            outcomes.push(Outcome {
                id: event.id,
                label: Some(event.label),
                fate,
            });
        }
        if !outcomes.is_empty() {
            let mut score = Score::default();
            for outcome in &outcomes {
                score.add(outcome);
                total.add(outcome);
            }
            report.insert("events".to_owned(), score.json());
            let each = outcomes.iter().map(Outcome::json);
            report.insert("each_event".to_owned(), each.collect());
        }
        reports.push(Value::from(report));
    }

    let mut report = Map::new();
    report.insert("complete".to_owned(), (!player.is_stopped()).into());
    report.insert("speed".to_owned(), player.speed());
    report.insert("cameras".to_owned(), reports.into());
    if plan.labels.is_some() {
        let nowhere = labels.iter().filter(|entry| entry.camera.is_none());
        let (_, nowhere) = events(nowhere);
        for outcome in &nowhere {
            total.add(outcome);
        }
        report.insert("events_in_total".to_owned(), total.json());
        let nowhere = nowhere.iter().map(Outcome::json);
        report.insert("entries_without_camera".to_owned(), nowhere.collect());
    }
    if let Some(out) = &mut plan.out {
        out.is_done = true;
    }
    Ok(report.into())
}

/// Judges an event with the first mask that did not see it.
async fn fate(
    player: &mut Player,
    camera: &CameraFiles,
    masks: &[Taught],
    time: EventTime,
) -> Result<Fate, RunError> {
    if camera.segments.is_empty() {
        return Ok(Fate::Unjudged("no_files"));
    }
    if masks.is_empty() {
        return Ok(Fate::Unjudged("no_mask"));
    }
    let Some(mask) = masks.iter().find_map(|taught| taught.to_judge(time)) else {
        return Ok(Fate::Unjudged("mask_saw_the_event"));
    };
    let files = &camera.segments;
    let result = event::judge(player, &mask, &camera.name, files, time).await?;
    Ok(result.into())
}

fn size(taught: &Taught) -> Value {
    let (ms, [day, infrared]) = taught.size();
    json!({"learned_from_s": ms / 1000, "cells_by_day": day, "cells_in_infrared": infrared})
}
