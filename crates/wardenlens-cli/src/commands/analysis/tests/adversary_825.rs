//! Attacks on `analysis replay` (#825): verdicts on the wrong or on part of the video, causes, and the place of the mask file.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use wardenlens_core::motion::{Activity, Finding, MotionMask};

use super::super::event::{EventTime, Unjudged, Watch, judge};
use super::super::input::{CameraFiles, Segment, file_list};
use super::super::mask_file::{MaskFileError, append, create, load};
use super::super::player::Player;
use super::super::reader::{Cause, Hole};
use super::super::replay::{Plan, replay};
use super::super::taught::{Lessons, Ranges, Taught};
use super::event::{event, film, learned, report};
use super::run::{picture, pictures};
use super::{START, write};
use crate::args::{MeasureArgs, ReplayArgs};

/// Calm, then the learned cloth from second 12 to 14, then somebody who walks through from second 20 to 26.
fn cloth_then_a_person(dir: &std::path::Path) -> Segment {
    let (calm, near) = (picture(&[]), picture(&[(100, 100)]));
    let far = picture(&[(106, 100)]);
    let walk: Vec<_> = (0..30)
        .map(|n| picture(&[(10 + n * 8, 160), (10 + n * 8, 180)]))
        .collect();
    film(dir, "one.mp4", 0, 40, |tick| match tick {
        60..70 if tick % 2 == 0 => &near,
        60..70 => &far,
        100..130 => &walk[usize::try_from(tick - 100).unwrap()],
        _ => &calm,
    })
}

/// Runs the labels against `file` with a mask that learned the cloth a day before; the result and cause of each event.
async fn results(labels: &Value) -> Vec<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let films = dir.path().join("films");
    std::fs::create_dir(&films).unwrap();
    let file = cloth_then_a_person(&films);
    let masks = dir.path().join("masks");
    let mask = MotionMask::from_bytes(learned()).unwrap();
    let day = 86_400_000;
    let taught = Taught::restored(mask, Ranges(vec![(START - 2 * day, START - day)]));
    append(&mut create(&masks, &[]).unwrap(), "door", &[taught]).unwrap();
    let args = ReplayArgs {
        play: MeasureArgs {
            files: "".into(),
            decoder: "".into(),
            json: true,
        },
        labels: Some(write(dir.path(), "labels", labels.to_string().as_bytes())),
        masks: Some(masks),
        save_masks: None,
        areas: None,
    };
    let list = format!("door {START} {}\n", file.path.display());
    let plan = Plan::new(&args, file_list(list.as_bytes()).unwrap()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let report = replay(plan, pictures(dir.path(), ""), stop).await.unwrap();
    let each = report["cameras"][0]["each_event"].as_array().unwrap();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    each.iter()
        .map(|event| (text(&event["result"]), text(&event["why"])))
        .collect()
}

/// The control of the next test: with its end, the event is real.
#[tokio::test]
async fn an_event_with_its_end_shows_the_person_who_comes_late() {
    let labels = json!([{"cam": "door", "event": 1, "start_ms": START + 12_000, "end_ms": START + 26_000, "label": "real"}]);
    let expected = ("shown".to_owned(), "moved_outside".to_owned());
    assert_eq!(results(&labels).await, [expected]);
}

/// Without its end only the first 5 s of an event are looked at. What comes later is not known, so it is not judged.
#[tokio::test]
async fn an_event_without_an_end_is_never_filtered() {
    let entry = |event: u64, end: Option<(&str, Value)>| {
        let mut entry =
            json!({"cam": "door", "event": event, "start_ms": START + 12_000, "label": "real"});
        if let Some((key, value)) = end {
            entry[key] = value;
        }
        entry
    };
    let labels = json!([
        entry(1, None),
        entry(2, Some(("end_ms", Value::Null))),
        // A wrong key.
        entry(3, Some(("end", json!(START + 26_000)))),
    ]);
    let results = results(&labels).await;
    let filtered = results.iter().filter(|(result, _)| result == "filtered");
    assert_eq!(filtered.count(), 0, "{results:?}");
}

/// The clock went back by 40 s: two files show the time of the event, one with the cloth and one with a person. Which of them the
/// camera reported cannot be known.
#[tokio::test]
async fn an_event_whose_time_two_files_show_is_not_filtered() {
    let dir = tempfile::tempdir().unwrap();
    let (calm, near) = (picture(&[]), picture(&[(100, 100)]));
    let far = picture(&[(106, 100)]);
    let walk: Vec<_> = (0..30)
        .map(|n| picture(&[(10 + n * 8, 160), (10 + n * 8, 180)]))
        .collect();
    // Seconds 0 to 80, the cloth from 60 to 62.
    let before = film(dir.path(), "before", 0, 80, |tick| match tick {
        300..310 if tick % 2 == 0 => &near,
        300..310 => &far,
        _ => &calm,
    });
    // Seconds 40 to 100, the person from 60 to 66.
    let after = film(dir.path(), "after", 40_000, 60, |tick| match tick {
        100..130 => &walk[usize::try_from(tick - 100).unwrap()],
        _ => &calm,
    });
    let stop = Arc::new(AtomicBool::new(false));
    let mut player = Player::new(pictures(dir.path(), ""), stop);
    let files = [before, after];
    let found = judge(&mut player, learned(), None, "door", &files, event(60, 62)).await;
    assert_eq!(found.unwrap(), Err(Unjudged::Lost(Cause::Overlap)));
}

/// Calm frames of 200 ms in these stretches, and what is said of an event that needs 5 to 25.4 s.
fn calm(stretches: &[(i64, i64)], holes: &[(i64, i64, Cause)]) -> Result<Finding, Unjudged> {
    let mask = MotionMask::new();
    let (mut watch, mut frame) = (Watch::new(event(15, 20)), 0);
    for (from, to) in stretches {
        for at in (*from..=*to).step_by(200) {
            watch.observe(&report(frame, &[]), START + at, &mask);
            frame += 1;
        }
    }
    let holes = holes.iter().map(|&(from, to, why)| Hole {
        from: START + from,
        to: START + to,
        why,
    });
    watch.finish(&holes.collect::<Vec<_>>())
}

/// A hole that ended before the 10 s of the event did not take its video.
#[test]
fn the_cause_is_a_hole_that_the_event_needs() {
    use Cause::{DamagedFile, Gap, MissingFile};
    let missing = (0, 3000, MissingFile);
    let damaged = (3000, 40_000, DamagedFile);
    let nothing = calm(&[], &[missing, damaged]);
    assert_eq!(nothing, Err(Unjudged::Lost(DamagedFile)));
    let some = calm(&[(0, 1800)], &[(2000, 3000, Gap), damaged]);
    assert_eq!(some, Err(Unjudged::Lost(DamagedFile)));
}

/// The same from the files: the one before is gone, and that of the event is no recording.
#[tokio::test]
async fn a_missing_file_before_a_damaged_one_is_not_the_cause() {
    let dir = tempfile::tempdir().unwrap();
    let missing = Segment {
        path: dir.path().join("none"),
        start: START - 60_000,
    };
    let damaged = Segment {
        path: write(dir.path(), "damaged", b"this is no recording at all"),
        start: START,
    };
    let last = Segment {
        path: dir.path().join("none, too"),
        start: START + 60_000,
    };
    let alone = {
        let stop = Arc::new(AtomicBool::new(false));
        let mut player = Player::new(pictures(dir.path(), ""), stop);
        let files = [damaged.clone(), last.clone()];
        let found = judge(&mut player, learned(), None, "door", &files, event(20, 22)).await;
        found.unwrap()
    };
    assert!(matches!(alone, Err(Unjudged::Lost(_))), "{alone:?}");
    let stop = Arc::new(AtomicBool::new(false));
    let mut player = Player::new(pictures(dir.path(), ""), stop);
    let files = [missing, damaged, last];
    let found = judge(&mut player, learned(), None, "door", &files, event(20, 22)).await;
    assert_eq!(found.unwrap(), alone);
}

/// ADR 0017 section 10: "a judge that missed frames in between" is unjudged, also when it had given up before that.
#[test]
fn missed_frames_after_the_judge_gave_up_are_told() {
    let mask = MotionMask::new();
    let mut watch = Watch::new(event(15, 40));
    for frame in 0..300 {
        let mut report = report(frame, &[]);
        // Second 30: 15 s after the open, when nothing can be found in time any more.
        if (150..175).contains(&frame) {
            report.activity = Activity::WarmingUp;
        }
        let at = START + i64::try_from(frame).unwrap() * 200;
        watch.observe(&report, at, &mask);
    }
    assert_eq!(watch.finish(&[]), Err(Unjudged::MissingFrames));
}

/// The same directories of the recorder, written in another way.
#[test]
fn a_mask_file_is_not_put_beside_the_days_of_a_camera() {
    let dir = tempfile::tempdir().unwrap();
    let door = dir.path().join("recordings/door");
    std::fs::create_dir_all(door.join("2026-01-31")).unwrap();
    std::fs::write(door.join("2026-01-31/134500-000.mp4"), "x").unwrap();
    for path in [
        "2026-01-31/134500-000.mp4",
        "2026-01-31/./134500-000.mp4",
        "2026-01-31//134500-000.mp4",
        "2026-01-31/../2026-01-31/134500-000.mp4",
    ] {
        let list = format!("door {START} {}/{path}\n", door.display());
        let cameras: Vec<CameraFiles> = file_list(list.as_bytes()).unwrap();
        let result = create(&door.join("masks"), &cameras);
        let is_refused = matches!(result, Err(MaskFileError::AmongRecordings));
        let _ = std::fs::remove_file(door.join("masks"));
        assert!(is_refused, "{path}: {result:?}");
    }
}

/// A mask that has learned something has seen something. Without that it could judge what it learned from.
#[test]
fn a_mask_that_says_it_saw_nothing_but_has_learned_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("masks");
    let mask = MotionMask::from_bytes(learned()).unwrap();
    let taught = Taught::restored(mask, Ranges::default());
    append(&mut create(&path, &[]).unwrap(), "door", &[taught]).unwrap();
    let loaded = load(&path);
    let may_judge = loaded.is_ok_and(|masks| {
        let mut masks = masks.iter();
        masks.any(|(_, taught)| taught.to_judge(event(15, 20)).is_some())
    });
    assert!(!may_judge);
}

/// What a mask saw is the same after a round trip, so a second run has the same right to judge.
#[test]
fn a_kept_mask_may_judge_exactly_what_the_learned_one_may() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("masks");
    let events = [event(2000, 2002), event(9000, 9100), event(9050, 9051)];
    let mut lessons = Lessons::new(&events, true, None);
    for frame in 0..60_000 {
        let at = START + i64::try_from(frame).unwrap() * 200;
        lessons.observe(&report(frame, &[]), at);
    }
    let masks = lessons.into_masks();
    append(&mut create(&path, &[]).unwrap(), "door", &masks).unwrap();
    let kept = load(&path).unwrap();
    assert_eq!(kept.len(), masks.len());
    let mut judged = 0;
    for start in (-400..12_500).step_by(37) {
        let event = EventTime {
            start: START + start * 1000,
            close: START + start * 1000 + 5000,
        };
        for (mask, (_, kept)) in masks.iter().zip(&kept) {
            let may = mask.to_judge(event);
            assert_eq!(may, kept.to_judge(event), "{start}");
            judged += u32::from(may.is_some());
        }
    }
    assert!(judged > 0);
}
