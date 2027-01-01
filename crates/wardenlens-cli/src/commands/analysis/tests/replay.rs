//! Whole runs of `replay`: lists, labels and mask files in, the report out.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use wardenlens_core::motion::{AreasEditError, MotionMask};
use wardenlens_decode::DecoderCommand;

use super::super::RunError;
use super::super::areas_file::AreasFileError;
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
        areas: None,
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

/// Of an event that was judged, or not, with the mask of 16 cells.
fn result(event: &str, label: Option<&str>, result: &str, why: &str) -> Value {
    let cells = (result != "unjudged").then_some(16);
    json!({"event": event, "label": label, "result": result, "why": why, "mask_cells": cells})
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
    // The second file is lost; the yard has a file, but no mask, and the mask of the gate has seen the event.
    let list = format!(
        "door {START} {one}\ndoor {} {}\nyard {START} {one}\ngate {START} {one}\n",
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
    let mut out = create(&masks, &[]).unwrap();
    append(&mut out, "door", &taught).unwrap();
    append(&mut out, "gate", &taught[..1]).unwrap();
    let labels = json!([
        entry("door", 1, 12, "wind"),
        entry("door", 2, 40, "real"),
        entry("door", 3, 40 - 86_400, "streak"),
        entry("door", 4, 12, "ghost"),
        entry("yard", 1, 12, "wind"),
        entry("gate", 1, 12, "wind"),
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
    let names = [0, 1, 2, 3].map(|n| report["cameras"][n]["camera"].clone());
    assert_eq!(names, ["door", "yard", "gate", "shed"].map(Value::from));
    let door = &report["cameras"][0];
    let expected = json!([
        result("3", Some("streak"), "unjudged", "no_video"),
        result("4", None, "unjudged", "bad_label"),
        result("1", Some("wind"), "filtered", "usual_motion"),
        result("2", Some("real"), "unjudged", "missing_file"),
    ]);
    assert_eq!(door["each_event"], expected);
    // It judges and does not learn.
    assert_eq!(door.get("learning"), None);
    let size = |seconds: i64| json!({"learned_from_s": seconds, "cells_by_day": 0, "cells_in_infrared": 16, "complete": true});
    assert_eq!(door["masks"], json!([size(2 * 86_400), size(86_400)]));
    let [yard, gate, shed] = [1, 2, 3].map(|n| report["cameras"][n]["each_event"].clone());
    assert_eq!(
        yard,
        json!([result("1", Some("wind"), "unjudged", "no_mask")])
    );
    let saw = result("1", Some("wind"), "unjudged", "mask_saw_the_event");
    assert_eq!(gate, json!([saw]));
    assert_eq!(
        shed,
        json!([result("1", Some("light"), "unjudged", "no_files")])
    );
    let nowhere = json!([result("9", Some("wind"), "unjudged", "bad_camera")]);
    assert_eq!(report["entries_without_camera"], nowhere);

    let own = &door["events"];
    assert_eq!(sums(own, "false_alarms"), [2, 1, 0, 1]);
    assert_eq!(sums(own, "real"), [1, 0, 0, 1]);
    let total = &report["events_in_total"];
    assert_eq!(sums(total, "false_alarms"), [6, 1, 0, 5]);
    assert_eq!(sums(total, "false_alarms_without_light"), [5, 1, 0, 4]);
    assert_eq!(sums(total, "real"), [1, 0, 0, 1]);
    let wrong = json!({"bad_label": 1});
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

/// The controller draws an area over the recordings and reads how many events it hides. Only the camera it is for has it.
#[tokio::test]
async fn events_that_moved_only_where_nobody_watches_are_counted_as_such() {
    let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let one = windy(dir.path()).path.display().to_string();
    let list = format!("door {START} {one}\nyard {START} {one}\ngate {START} {one}\n");
    let masks = away.path().join("masks");
    let mut out = create(&masks, &[]).unwrap();
    let day = 86_400_000;
    for name in ["door", "yard", "gate"] {
        let mask = MotionMask::from_bytes(learned()).unwrap();
        let taught = Taught::restored(mask, Ranges(vec![(START - 2 * day, START - day)]));
        append(&mut out, name, &[taught]).unwrap();
    }
    let labels = ["door", "yard", "gate"].map(|name| entry(name, 1, 12, "wind"));
    let labels = write_json(away.path().join("labels"), &json!(labels));
    // The cloth moves in columns and rows 10 to 12.
    let place = |columns: std::ops::Range<u32>| -> Vec<[u32; 2]> {
        columns.flat_map(|c| (9..14).map(move |r| [c, r])).collect()
    };
    let areas = json!({
        "door": {"not_watched": place(9..14), "locked": [[0, 0]]},
        "gate": {"locked": place(9..14)},
    });
    let mut args = args(Some(labels), Some(masks), None);
    args.areas = Some(write_json(away.path().join("areas"), &areas));
    let decoder = pictures(away.path(), "");
    let report = run(&args, &list, decoder).await.unwrap();
    let [door, yard, gate] = [0, 1, 2].map(|n| &report["cameras"][n]);
    let why = |camera: &Value| {
        let event = &camera["each_event"][0];
        (event["result"].clone(), event["why"].clone())
    };
    assert_eq!(why(door), (json!("filtered"), json!("not_watched")));
    assert_eq!(why(yard), (json!("filtered"), json!("usual_motion")));
    assert_eq!(why(gate), (json!("shown"), json!("moved_outside")));
    let cells = json!({"not_watched": 25, "added": 0, "removed": 0, "locked": 1});
    assert_eq!(door["areas"], cells);
    assert_eq!(yard.get("areas"), None);
    // The size is that of what the mask still ignores.
    assert_eq!(door["masks"][0]["cells_in_infrared"], 0);
    let total = &report["events_in_total"]["by_label"]["wind"];
    let filtered = json!({"not_watched": 1, "usual_motion": 1});
    assert_eq!(total["filtered"], filtered);
}

#[test]
fn areas_that_cannot_be_used_end_the_run_before_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("areas");
    let error = |text: &str| {
        std::fs::write(&path, text).unwrap();
        let mut args = args(None, None, Some(dir.path().join("masks")));
        args.areas = Some(path.clone());
        let list = file_list(format!("door {START} x\n").as_bytes()).unwrap();
        let error = Plan::new(&args, list).err().unwrap();
        assert!(!dir.path().join("masks").exists());
        match error {
            RunError::AreasFile(error) => error,
            other => panic!("{other:?}"),
        }
    };
    for text in [
        "",
        "[]",
        r#"{"door": []}"#,
        r#"{"door": {"added": [[1]]}}"#,
        r#"{"door": {"added": [[1, -1]]}}"#,
    ] {
        assert!(matches!(error(text), AreasFileError::Format(_)), "{text}");
    }
    let unknown = error(r#"{"door": {"ignored": []}}"#);
    assert!(matches!(unknown, AreasFileError::UnknownList));
    for (name, shown) in [("dor", "dor"), ("/a secret path", "?")] {
        let text = json!({name: {"added": [[1, 1]]}}).to_string();
        let error = error(&text);
        assert!(matches!(&error, AreasFileError::UnknownCamera(name) if name == shown));
        assert!(!error.to_string().contains("secret"));
    }
    let twice = error(r#"{"door": {"added": [[1, 1]], "not_watched": [[1, 1]]}}"#);
    let two_marks = AreasEditError::TwoMarks { column: 1, row: 1 };
    assert!(matches!(
        twice,
        AreasFileError::Areas { camera, source } if camera == "door" && source == two_marks
    ));
    let mut missing = args(None, None, Some(dir.path().join("masks")));
    missing.areas = Some(dir.path().join("none"));
    let error = Plan::new(&missing, Vec::new()).err().unwrap();
    assert!(matches!(
        error,
        RunError::AreasFile(AreasFileError::Read(InputError::Read { .. }))
    ));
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
    let mask =
        json!({"learned_from_s": 1, "cells_by_day": 0, "cells_in_infrared": 0, "complete": true});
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

fn sums(score: &Value, key: &str) -> [u64; 4] {
    ["events", "filtered", "left", "unjudged"].map(|part| score[key][part].as_u64().unwrap())
}

/// "real: 0 filtered" proves nothing if the mask has learned nothing.
#[tokio::test]
async fn a_judgement_with_an_empty_mask_is_told_apart() {
    let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = windy(dir.path());
    let one = file.path.display();
    let list = format!("door {START} {one}\nyard {START} {one}\n");
    let masks = away.path().join("masks");
    let mut out = create(&masks, &[]).unwrap();
    let day = 86_400_000;
    let saw = || Ranges(vec![(START - 2 * day, START - day)]);
    let mask = MotionMask::from_bytes(learned()).unwrap();
    append(&mut out, "door", &[Taught::restored(mask, saw())]).unwrap();
    append(
        &mut out,
        "yard",
        &[Taught::restored(MotionMask::new(), saw())],
    )
    .unwrap();
    let labels = json!([
        entry("door", 1, 12, "wind"),
        entry("yard", 1, 12, "real"),
        entry("yard", 2, -90, "real")
    ]);
    let labels = write_json(away.path().join("labels"), &labels);
    let decoder = pictures(away.path(), "");
    let report = run(&args(Some(labels), Some(masks), None), &list, decoder)
        .await
        .unwrap();
    let cells = |camera: usize, event: usize| {
        let event = &report["cameras"][camera]["each_event"][event];
        (event["result"].clone(), event["mask_cells"].clone())
    };
    assert_eq!(cells(0, 0), (json!("filtered"), json!(16)));
    assert_eq!(cells(1, 0), (json!("unjudged"), Value::Null));
    assert_eq!(cells(1, 1), (json!("shown"), json!(0)));
    let total = &report["events_in_total"];
    let empty = |part: &Value| part["judged_with_empty_mask"].clone();
    assert_eq!(empty(&total["real"]), 1);
    assert_eq!(empty(&total["by_label"]["real"]), 1);
    assert_eq!(empty(&total["false_alarms"]), 0);
}

/// Whatever is wrong with the entry of a real event, it is seen in the sum of the real ones.
#[tokio::test]
async fn a_wrong_entry_keeps_its_label() {
    let dir = tempfile::tempdir().unwrap();
    let list = format!("yard {START} {}\n", dir.path().join("x").display());
    let mut no_time = entry("door", 1, 12, "real");
    no_time["start_ms"] = json!("noon");
    let mut no_end = entry("door", 6, 12, "real");
    no_end["end_ms"] = Value::Null;
    let labels = json!([
        no_time,
        // Which of them is right cannot be known.
        entry("door", 2, 12, "wind"),
        entry("door", 2, 12, "real"),
        entry("door", 3, 12, "real"),
        entry("door", 3, 13, "real"),
        // The same entry twice is one event.
        entry("door", 4, 12, "wind"),
        entry("door", 4, 12, "wind"),
        entry("/door", 5, 12, "real"),
        no_end,
    ]);
    let labels = write_json(dir.path().join("labels"), &labels);
    let decoder = DecoderCommand::new(dir.path().join("none"), "/fake/decoder").unwrap();
    let report = run(&args(Some(labels), None, None), &list, decoder)
        .await
        .unwrap();
    let total = &report["events_in_total"];
    let real = json!({"bad_time": 1, "contradiction": 3, "bad_camera": 1, "no_end": 1});
    assert_eq!(total["by_label"]["real"]["unjudged"], real);
    let wind = json!({"contradiction": 1, "no_files": 1});
    assert_eq!(total["by_label"]["wind"]["unjudged"], wind);
    let other = json!({"duplicate_event": 1});
    assert_eq!(total["by_label"]["bad_entry"]["unjudged"], other);
    assert_eq!(sums(total, "real"), [6, 0, 0, 6]);
}

/// One wrong time must not keep the video from the mask that judges the others.
#[tokio::test]
async fn an_event_outside_the_files_hides_no_video() {
    let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let calm = picture(&[]);
    let files = [0, 3600].map(|at| film(dir.path(), &at.to_string(), at * 1000, 4, |_| &calm));
    let list = files
        .iter()
        .map(|file| format!("door {} {}\n", file.start, file.path.display()));
    let list = list.collect::<String>();
    // The last file can be 600 s long, up to second 4200.
    let until = |event: u64, end: i64| {
        let mut entry = entry("door", event, 3601, "wind");
        entry["end_ms"] = json!(START + end);
        entry
    };
    let labels = json!([
        until(1, 4_194_600),
        until(2, 4_194_601),
        until(3, 900_000_000),
        entry("door", 4, 9, "wind"),
        entry("door", 5, -90_000, "wind"),
    ]);
    let labels = write_json(away.path().join("labels"), &labels);
    let out = away.path().join("masks");
    let saving = args(Some(labels), None, Some(out.clone()));
    let report = run(&saving, &list, pictures(away.path(), ""))
        .await
        .unwrap();
    let each = report["cameras"][0]["each_event"].as_array().unwrap();
    let why = each.iter().map(|event| {
        (
            event["event"].as_str().unwrap(),
            event["why"].as_str().unwrap(),
        )
    });
    let expected = [
        ("2", "no_video"),
        // Longer than an hour.
        ("3", "bad_time"),
        ("4", "no_video"),
        ("5", "no_video"),
        ("1", "gap"),
    ];
    assert_eq!(why.collect::<Vec<_>>(), expected);
    // That of everything, and that of the one event, which saw the first file.
    let saw = load(&out).unwrap();
    let saw = saw.iter().map(|(_, taught)| taught.to_keep().1.0.len());
    assert_eq!(saw.collect::<Vec<_>>(), [2, 1]);
}

/// A mask of a stopped run has learned less than its files hold. That is told in this run and in the one that judges with it.
#[tokio::test]
async fn a_mask_of_a_stopped_run_is_marked() {
    let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let calm = picture(&[]);
    let file = film(dir.path(), "1", 0, 2, |_| &calm);
    let list = format!("door {START} {}\n", file.path.display());
    let labels = write_json(
        away.path().join("labels"),
        &json!([entry("door", 1, 12, "real")]),
    );
    for is_stopped in [true, false] {
        let out = away.path().join(is_stopped.to_string());
        let saving = args(None, None, Some(out.clone()));
        let plan = Plan::new(&saving, file_list(list.as_bytes()).unwrap()).unwrap();
        let stop = Arc::new(AtomicBool::new(is_stopped));
        let report = replay(plan, pictures(away.path(), ""), stop).await.unwrap();
        let complete = |report: &Value| report["cameras"][0]["masks"][0]["complete"].clone();
        assert_eq!(complete(&report), !is_stopped);
        let judging = args(Some(labels.clone()), Some(out), None);
        let report = run(&judging, &list, pictures(away.path(), ""))
            .await
            .unwrap();
        assert_eq!(complete(&report), !is_stopped);
    }
}

/// The user has removed the file, and another run has made one of the same name.
#[test]
fn a_failed_run_removes_only_its_own_mask_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("masks");
    let plan = Plan::new(&args(None, None, Some(out.clone())), Vec::new()).unwrap();
    // Kept, so that its number is not used again.
    std::fs::rename(&out, dir.path().join("mine")).unwrap();
    std::fs::write(&out, "of another run").unwrap();
    drop(plan);
    assert_eq!(std::fs::read(&out).unwrap(), b"of another run");
}
