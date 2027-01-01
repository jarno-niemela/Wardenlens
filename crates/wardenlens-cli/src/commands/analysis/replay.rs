//! `wardenlens analysis replay`: labelled events against the judge, by the protocol of ADR 0017 section 10.
//!
//! One pass over all files of a camera teaches a mask for each half of its labelled events, which does not see that half.
//! Then each event is judged with a mask that saw nothing near it, by [`event::judge`]. Masks can be written to a
//! file and read back, so that learning and judging can be two runs. Areas like those of a user can be given for both (#942).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Map, Value, json};
use wardenlens_core::motion::{AreaMark, AreasEdit};
use wardenlens_decode::DecoderCommand;

use super::RunError;
use super::areas_file::{self, AreasFileError};
use super::event::{self, EventTime, Unjudged};
use super::input::{CameraFiles, Segment, read};
use super::labels::{self, Label, Labelled};
use super::mask_file;
use super::player::Player;
use super::reader::LONGEST_FILE_MS;
use super::score::{Fate, Outcome, Score};
use super::taught::{Lessons, Taught};
use crate::args::ReplayArgs;

/// Everything the user named, read before the run starts.
pub(super) struct Plan {
    cameras: Vec<CameraFiles>,
    labels: Option<Vec<Labelled>>,
    /// The masks to judge with; without them they are learned.
    given: Option<Vec<(String, Taught)>>,
    /// The areas of the cameras that have any.
    areas: BTreeMap<String, AreasEdit>,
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

    /// Whether the path still leads to this file. The user can have removed it, and another run made one of the same name.
    fn is_there(&self) -> std::io::Result<bool> {
        let (own, there) = (self.file.metadata()?, self.path.symlink_metadata()?);
        Ok((own.dev(), own.ino()) == (there.dev(), there.ino()))
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if !self.is_done && self.is_there().unwrap_or(false) {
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
        let areas = match &args.areas {
            Some(path) => {
                let bytes = read(path, "the areas").map_err(AreasFileError::from)?;
                areas_file::areas(&bytes, &cameras)?
            }
            None => BTreeMap::new(),
        };
        let out = args.save_masks.as_ref();
        let out = out
            .map(|path| NewFile::create(path, &cameras))
            .transpose()?;
        // The events of a camera without files are counted too.
        let mut known: HashSet<_> = cameras.iter().map(|camera| camera.name.clone()).collect();
        for name in labels
            .iter()
            .flatten()
            .filter_map(|entry| entry.camera.as_ref())
        {
            if known.insert(name.clone()) {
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
            areas,
            out,
        })
    }
}

/// A labelled event that can be judged.
struct Event {
    id: String,
    label: Option<Label>,
    time: EventTime,
}

/// Sorts out the entries that name no event, and those of a time that the files cannot have: one wrong time would keep nearly all of the
/// video from the mask that judges the others.
fn events(entries: &[&Labelled], files: &[Segment]) -> (Vec<Event>, Vec<Outcome>) {
    let can_have = |time: EventTime| {
        let (from, to) = time.needs();
        let last = files.last().map(|file| file.start);
        let is_after = last.is_some_and(|last| to > last.saturating_add(LONGEST_FILE_MS));
        !is_after && files.first().is_none_or(|first| first.start <= from)
    };
    let (mut events, mut wrong) = (Vec::new(), Vec::new());
    for entry in entries {
        let (id, label) = (entry.id.clone(), entry.label);
        let time = entry.event.and_then(|time| {
            let no_video = Unjudged::NoVideo.as_str();
            can_have(time).then_some(time).ok_or(no_video)
        });
        match time {
            Ok(time) => events.push(Event { id, label, time }),
            Err(why) => wrong.push(Outcome {
                id,
                label,
                fate: Fate::Unjudged(why),
                mask_cells: None,
            }),
        }
    }
    events.sort_by_key(|event| event.time.start);
    (events, wrong)
}

fn by_camera(entries: &[Labelled]) -> HashMap<Option<&str>, Vec<&Labelled>> {
    let mut cameras: HashMap<_, Vec<_>> = HashMap::new();
    for entry in entries {
        let camera = cameras.entry(entry.camera.as_deref());
        camera.or_default().push(entry);
    }
    cameras
}

pub(super) async fn replay(
    mut plan: Plan,
    command: DecoderCommand,
    stop: Arc<AtomicBool>,
) -> Result<Value, RunError> {
    let mut player = Player::new(command, stop);
    let (mut reports, mut total) = (Vec::new(), Score::default());
    let labels = by_camera(plan.labels.as_deref().unwrap_or_default());
    let of = |camera| labels.get(&camera).map_or(&[][..], Vec::as_slice);
    for camera in &plan.cameras {
        let (events, mut outcomes) = events(of(Some(&camera.name)), &camera.segments);
        let mut report = Map::new();
        report.insert("camera".to_owned(), camera.name.as_str().into());
        report.insert("files".to_owned(), camera.segments.len().into());
        let areas = plan.areas.get(&camera.name);
        if let Some(areas) = areas {
            report.insert("areas".to_owned(), drawn(areas));
        }
        let masks: Vec<_> = if let Some(given) = &plan.given {
            own_masks(given, &camera.name, areas)
        } else {
            let times: Vec<_> = events.iter().map(|event| event.time).collect();
            let mut lessons = Lessons::new(&times, plan.out.is_some(), areas);
            if !lessons.is_empty() {
                let files = camera.segments.clone();
                let lesson = player.play(&camera.name, files, None, |shown| {
                    lessons.observe(shown.report, shown.at);
                });
                report.insert("learning".to_owned(), Box::pin(lesson).await?.json());
            }
            let mut masks = lessons.into_masks();
            for taught in &mut masks {
                taught.is_partial = player.is_stopped();
            }
            masks
        };
        if masks.iter().any(|taught| taught.is_partial) {
            let camera = camera.name.as_str();
            tracing::warn!(camera, "a mask is of a stopped run and has not learned all");
        }
        report.insert("masks".to_owned(), masks.iter().map(size).collect());
        if let Some(out) = &mut plan.out {
            mask_file::append(&mut out.file, &camera.name, &masks)?;
        }
        for event in events {
            let (fate, mask_cells) = fate(&mut player, camera, (&masks, areas), event.time).await?;
            outcomes.push(Outcome {
                id: event.id,
                label: event.label,
                fate,
                mask_cells,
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
        let (_, nowhere) = events(of(None), &[]);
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

/// The masks of this camera from a file, with the areas that are given.
fn own_masks(given: &[(String, Taught)], camera: &str, areas: Option<&AreasEdit>) -> Vec<Taught> {
    let own = given.iter().filter(|(name, _)| name == camera);
    let own = own.map(|(_, taught)| {
        let mut taught = taught.clone();
        if let Some(areas) = areas {
            taught.draw(areas);
        }
        taught
    });
    own.collect()
}

/// Judges an event with the first mask that did not see it, and tells how many cells that one has.
async fn fate(
    player: &mut Player,
    camera: &CameraFiles,
    (masks, areas): (&[Taught], Option<&AreasEdit>),
    time: EventTime,
) -> Result<(Fate, Option<u32>), RunError> {
    if camera.segments.is_empty() {
        return Ok((Fate::Unjudged("no_files"), None));
    }
    if masks.is_empty() {
        return Ok((Fate::Unjudged("no_mask"), None));
    }
    let Some(mask) = masks.iter().find_map(|taught| taught.to_judge(time)) else {
        return Ok((Fate::Unjudged("mask_saw_the_event"), None));
    };
    let files = &camera.segments;
    let result = event::judge(player, &mask, areas, &camera.name, files, time).await?;
    let cells = result.ok().map(|judged| judged.cells);
    Ok((result.map(|judged| judged.finding).into(), cells))
}

/// How many cells have each mark.
fn drawn(areas: &AreasEdit) -> Value {
    let cells = |mark| areas.cells(mark).len();
    json!({
        "not_watched": cells(AreaMark::NotWatched),
        "added": cells(AreaMark::Added),
        "removed": cells(AreaMark::Removed),
        "locked": cells(AreaMark::Locked),
    })
}

fn size(taught: &Taught) -> Value {
    let (ms, [day, infrared]) = taught.size();
    json!({"learned_from_s": ms / 1000, "cells_by_day": day, "cells_in_infrared": infrared, "complete": !taught.is_partial})
}
