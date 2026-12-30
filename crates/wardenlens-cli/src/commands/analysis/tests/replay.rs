//! Whole runs of `replay`: lists, labels and mask files in, the report out.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use wardenlens_core::motion::MotionMask;
use wardenlens_decode::DecoderCommand;

use super::super::RunError;
use super::super::input::{InputError, Segment, file_list};
use super::super::mask_file::{MaskFileError, append, create, load};
use super::super::replay::{Plan, replay};
use super::super::taught::{Ranges, Taught};
use super::START;
use super::event::{film, learned};
use super::run::{launcher, picture, pictures};
use crate::args::{MeasureArgs, ReplayArgs};

fn args(
    labels: Option<PathBuf>,
    masks: Option<PathBuf>,
    save_masks: Option<PathBuf>,
) -> ReplayArgs {
    ReplayArgs {
        play: MeasureArgs {
            files: PathBuf::new(),
            decoder: PathBuf::new(),
            json: true,
        },
        labels,
        masks,
        save_masks,
    }
}

async fn run(args: &ReplayArgs, list: &str, decoder: DecoderCommand) -> Result<Value, RunError> {
    let cameras = file_list(list.as_bytes()).unwrap();
    let plan = Plan::new(args, cameras)?;
    replay(plan, decoder, Arc::new(AtomicBool::new(false))).await
}

fn write_json(path: PathBuf, value: &Value) -> PathBuf {
    std::fs::write(&path, value.to_string()).unwrap();
    path
}

/// An event that begins `start` seconds after START and moves for 2 s.
fn entry(cam: &str, event: u64, start: i64, label: &str) -> Value {
    let start = START + start * 1000;
    json!({"cam": cam, "event": event, "start_ms": start, "end_ms": start + 2000, "label": label})
}

fn result(event: &str, label: Option<&str>, result: &str, why: &str) -> Value {
    json!({"event": event, "label": label, "result": result, "why": why})
}

/// Everything in `dir`, with its content.
fn listing(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let entries = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let mut all: Vec<_> = entries
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect();
    all.sort();
    all
}

/// 20 s in which the cloth that [`learned`] knows moves from second 12 to 14.
fn windy(dir: &Path) -> Segment {
    let (calm, near) = (picture(&[]), picture(&[(100, 100)]));
    let far = picture(&[(106, 100)]);
    film(dir, "one.mp4", 0, 20, |tick| match tick {
        60..70 if tick % 2 == 0 => &near,
        60..70 => &far,
        _ => &calm,
    })
}

/// Judging with a mask from an earlier run: one event of each kind of end, per camera and in total.
#[tokio::test]
async fn labelled_events_are_judged_with_a_mask_of_an_earlier_run() {
    let dir = tempfile::tempdir().unwrap();
    let films = dir.path().join("films");
    std::fs::create_dir(&films).unwrap();
    let file = windy(&films);
    let one = file.path.display();
    // The second file is lost; the yard has a file, but no mask.
    let list = format!(
        "door {START} {one}\ndoor {} {}\nyard {START} {one}\n",
        START + 20_000,
        films.join("two.mp4").display(),
    );
    let masks = dir.path().join("masks");
    let saw = |ranges: &[(i64, i64)]| {
        let mask = MotionMask::from_bytes(learned()).unwrap();
        Taught::restored(mask, Ranges(ranges.to_vec()))
    };
    // The first mask has seen everything, and the second one ends a day before.
    let day = 86_400_000;
    let taught = [
        saw(&[(START - day, START + day)]),
        saw(&[(START - 2 * day, START - day)]),
    ];
    append(&mut create(&masks, &[]).unwrap(), "door", &taught).unwrap();
    let labels = json!([
        entry("door", 1, 12, "wind"),
        entry("door", 2, 40, "real"),
        entry("door", 3, 40 - 86_400, "streak"),
        entry("door", 4, 12, "ghost"),
        entry("yard", 1, 12, "wind"),
        entry("shed", 1, 12, "light"),
        entry("no/where", 9, 12, "wind"),
    ]);
    let labels = write_json(dir.path().join("labels"), &labels);
    let before = listing(&films);
    let args = args(Some(labels), Some(masks), None);
    let decoder = pictures(dir.path(), "");
    let report = run(&args, &list, decoder).await.unwrap();

    assert_eq!(listing(&films), before);
    assert_eq!(report["complete"], true);
    let names = [0, 1, 2].map(|n| report["cameras"][n]["camera"].clone());
    assert_eq!(names, ["door", "yard", "shed"].map(Value::from));
    let door = &report["cameras"][0];
    let expected = json!([
        result("4", None, "unjudged", "bad_label"),
        result("3", Some("streak"), "unjudged", "mask_saw_the_event"),
        result("1", Some("wind"), "filtered", "usual_motion"),
        result("2", Some("real"), "unjudged", "missing_file"),
    ]);
    assert_eq!(door["each_event"], expected);
    // It judges and does not learn.
    assert_eq!(door.get("learning"), None);
    let size = |seconds: i64| json!({"learned_from_s": seconds, "cells_by_day": 0, "cells_in_infrared": 16});
    assert_eq!(door["masks"], json!([size(2 * 86_400), size(86_400)]));
    let [yard, shed] = [1, 2].map(|n| report["cameras"][n]["each_event"].clone());
    assert_eq!(
        yard,
        json!([result("1", Some("wind"), "unjudged", "no_mask")])
    );
    assert_eq!(
        shed,
        json!([result("1", Some("light"), "unjudged", "no_files")])
    );
    let nowhere = json!([result("9", None, "unjudged", "bad_camera")]);
    assert_eq!(report["entries_without_camera"], nowhere);

    let sum = |score: &Value, key: &str| {
        ["events", "filtered", "left", "unjudged"].map(|part| score[key][part].as_u64().unwrap())
    };
    let own = &door["events"];
    assert_eq!(sum(own, "false_alarms"), [2, 1, 0, 1]);
    assert_eq!(sum(own, "real"), [1, 0, 0, 1]);
    let total = &report["events_in_total"];
    assert_eq!(sum(total, "false_alarms"), [4, 1, 0, 3]);
    assert_eq!(sum(total, "false_alarms_without_light"), [3, 1, 0, 2]);
    assert_eq!(sum(total, "real"), [1, 0, 0, 1]);
    let wrong = json!({"bad_label": 1, "bad_camera": 1});
    assert_eq!(total["by_label"]["bad_entry"]["unjudged"], wrong);
    // Names and counts only.
    let text = report.to_string();
    let place = dir.path().to_str().unwrap();
    for secret in [place, ".mp4", "no/where", "ghost"] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }
}

/// Learning: a mask for each half of the events and one of everything, which are kept for a later run.
#[tokio::test]
async fn learned_masks_are_kept_with_what_they_saw() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let far = [0, 3600, 7200].map(|at| film(dir.path(), &at.to_string(), at * 1000, 4, |_| &calm));
    let list = far
        .iter()
        .map(|file| format!("door {} {}\n", file.start, file.path.display()));
    let list = list.collect::<String>() + &format!("yard {START} {}\n", far[0].path.display());
    // The events are in the second and in the third file, which are too short to judge them.
    let labels = json!([
        entry("door", 2, 7201, "wind"),
        entry("door", 1, 3601, "wind")
    ]);
    let labels = write_json(dir.path().join("labels"), &labels);
    let out = dir.path().join("deeper");
    std::fs::create_dir(&out).unwrap();
    let refused = args(Some(labels.clone()), None, Some(dir.path().join("masks")));
    let decoder = pictures(dir.path(), "");
    let error = run(&refused, &list, decoder.clone()).await.unwrap_err();
    assert!(matches!(
        error,
        RunError::MaskFile(MaskFileError::AmongRecordings)
    ));

    // The place of the recordings counts, not that of the list.
    let away = tempfile::tempdir().unwrap();
    let out = away.path().join("masks");
    let saving = args(Some(labels), None, Some(out.clone()));
    let report = run(&saving, &list, decoder).await.unwrap();
    let door = &report["cameras"][0];
    let each = [("1", "wind"), ("2", "wind")]
        .map(|(id, label)| result(id, Some(label), "unjudged", "gap"));
    assert_eq!(door["each_event"], json!(each));
    assert_eq!(door["learning"]["time_ms"]["analysed"], 12_000);
    assert_eq!(door["learning"]["not_played"]["count"], json!({"gap": 2}));
    let kept = load(&out).unwrap();
    let saw = kept.iter().map(|(name, taught)| {
        let ranges = taught.to_keep().1.0.clone();
        let seconds = ranges
            .iter()
            .map(|(from, to)| ((from - START) / 1000, (to - START) / 1000));
        (name.as_str(), seconds.collect::<Vec<_>>())
    });
    let expected = [
        ("door", vec![(0, 3), (3600, 3603), (7200, 7203)]),
        ("door", vec![(0, 3), (7200, 7203)]),
        ("door", vec![(0, 3), (3600, 3603)]),
        // No event, so one mask only.
        ("yard", vec![(0, 3)]),
    ];
    assert_eq!(saw.collect::<Vec<_>>(), expected);
    assert_eq!(door["masks"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn without_labels_it_only_learns() {
    let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let calm = picture(&[]);
    let file = film(dir.path(), "1", 0, 2, |_| &calm);
    let list = format!("door {START} {}\n", file.path.display());
    let saving = args(None, None, Some(away.path().join("masks")));
    let decoder = pictures(dir.path(), "");
    let report = run(&saving, &list, decoder).await.unwrap();
    let keys = |value: &Value| {
        let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&report), ["cameras", "complete", "speed"]);
    let camera = &report["cameras"][0];
    assert_eq!(keys(camera), ["camera", "files", "learning", "masks"]);
    let mask = json!({"learned_from_s": 1, "cells_by_day": 0, "cells_in_infrared": 0});
    assert_eq!(camera["masks"], json!([mask]));
}

/// Without a use for a mask the video is not played. The launcher would fail the run.
#[tokio::test]
async fn a_camera_without_events_is_not_played() {
    let dir = tempfile::tempdir().unwrap();
    let list = format!("door {START} {}\n", dir.path().join("x").display());
    let labels = write_json(dir.path().join("labels"), &json!([]));
    let decoder = DecoderCommand::new(dir.path().join("none"), "/fake/decoder").unwrap();
    let report = run(&args(Some(labels), None, None), &list, decoder)
        .await
        .unwrap();
    let expected = json!({"camera": "door", "files": 1, "masks": []});
    assert_eq!(report["cameras"], json!([expected]));
}

/// A run that fails leaves no mask file behind, or the same command would fail again for another reason.
#[tokio::test]
async fn a_failed_run_leaves_no_mask_file() {
    let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let calm = picture(&[]);
    let file = film(dir.path(), "1", 0, 2, |_| &calm);
    let list = format!("door {START} {}\n", file.path.display());
    let out = away.path().join("masks");
    let saving = args(None, None, Some(out.clone()));
    let missing = DecoderCommand::new(dir.path().join("none"), "/fake/decoder").unwrap();
    let error = run(&saving, &list, missing).await.unwrap_err();
    assert!(matches!(error, RunError::Decoder(_)), "{error:?}");
    assert!(!out.exists());
    // A file that was there before is not ours to remove.
    std::fs::write(&out, "mine").unwrap();
    let decoder = launcher(dir.path(), "exit 3");
    let error = run(&saving, &list, decoder).await.unwrap_err();
    assert!(matches!(
        error,
        RunError::MaskFile(MaskFileError::Create(_))
    ));
    assert_eq!(std::fs::read(&out).unwrap(), b"mine");
}

/// What was learned until then is kept: the file says what each mask saw. No event has a verdict.
#[tokio::test]
async fn a_stopped_run_says_so_and_keeps_its_masks() {
    let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let calm = picture(&[]);
    let file = film(dir.path(), "1", 0, 2, |_| &calm);
    let list = format!("door {START} {}\n", file.path.display());
    let labels = write_json(
        dir.path().join("labels"),
        &json!([entry("door", 1, 12, "real")]),
    );
    let out = away.path().join("masks");
    let saving = args(Some(labels), None, Some(out.clone()));
    let plan = Plan::new(&saving, file_list(list.as_bytes()).unwrap()).unwrap();
    let decoder = launcher(dir.path(), "exit 3");
    let report = replay(plan, decoder, Arc::new(AtomicBool::new(true)))
        .await
        .unwrap();
    assert_eq!(report["complete"], false);
    let each = json!([result("1", Some("real"), "unjudged", "stopped")]);
    assert_eq!(report["cameras"][0]["each_event"], each);
    assert_eq!(load(&out).unwrap().len(), 2);
}

#[test]
fn a_wrong_file_ends_the_run_before_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let wrong = dir.path().join("wrong");
    std::fs::write(&wrong, "{}").unwrap();
    let error = |args: &ReplayArgs| Plan::new(args, Vec::new()).err().unwrap();
    let labels = error(&args(Some(wrong.clone()), None, None));
    assert!(matches!(labels, RunError::Input(InputError::NotLabels)));
    let masks = error(&args(None, Some(wrong), None));
    assert!(matches!(masks, RunError::MaskFile(MaskFileError::Format)));
}
