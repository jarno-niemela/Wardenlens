//! Attacks on the numbers of `analysis measure` (#866): what is lost must be told, with its length.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use wardenlens_core::motion::{Activity, Blob, Mode, MotionMask, Report, TrackId, ValidFrame};
use wardenlens_decode::DECODER_ARGS;

use super::super::input::file_list;
use super::super::measure;
use super::super::measure::Measures;
use super::run::{assert_adds_up, launcher, picture, pictures, pictures_with, run};
use super::{START, clips, recording, write};

/// GOPs of 2 s, each picture 200 ms, at these seconds.
fn still_file(starts_ms: &[u64]) -> Vec<u8> {
    let still = picture(&[]);
    let gops: Vec<_> = starts_ms
        .iter()
        .map(|&at| (at, 200, vec![still.as_slice(); 10]))
        .collect();
    recording(&gops)
}

fn listed(dir: &Path, files: &[(i64, Vec<u8>)]) -> String {
    let mut list = String::new();
    for (n, (at, bytes)) in files.iter().enumerate() {
        let path = write(dir, &format!("f{n}"), bytes);
        writeln!(list, "a {} {}", START + at, path.display()).unwrap();
    }
    list
}

fn seconds(report: &Value, why: &str) -> i64 {
    report["cameras"][0]["not_played"]["seconds"][why]
        .as_i64()
        .unwrap_or(0)
}

/// All the seconds told as lost, and those that were analysed, in tenths.
fn accounted(report: &Value) -> f64 {
    let camera = &report["cameras"][0];
    let lost: f64 = camera["not_played"]["seconds"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_f64().unwrap())
        .sum();
    let frames: f64 = camera["learning"]["frames"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_f64().unwrap())
        .sum();
    lost + frames / 5.0
}

/// 10 files of one GOP of 2 s with gaps between them, and a decoder that decodes nothing.
#[tokio::test]
async fn short_pieces_that_the_decoder_does_not_decode_are_told() {
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<_> = (0..10).map(|n| (n * 10_000, still_file(&[0]))).collect();
    let list = listed(dir.path(), &files);
    let report = run(&list, launcher(dir.path(), "cat > /dev/null; exit 0"))
        .await
        .unwrap();
    assert_eq!(report["speed"]["video_s"], 0);
    assert_ne!(seconds(&report, "decoder_failed"), 0, "{report}");
}

/// Pauses of 1 s between GOPs of 2 s: a third of the time is missing.
#[tokio::test]
async fn many_short_gaps_are_told() {
    let dir = tempfile::tempdir().unwrap();
    let starts: Vec<u64> = (0..10).map(|n| n * 3000).collect();
    let list = listed(dir.path(), &[(0, still_file(&starts))]);
    let report = run(&list, pictures(dir.path(), "")).await.unwrap();
    // From 0 to 29 s.
    assert!(
        accounted(&report) >= 28.0,
        "{} {report}",
        accounted(&report)
    );
}

/// The last GOP starts 1.5 s before the end of what is known and shows 10.5 s that nothing else shows.
#[tokio::test]
async fn the_new_part_of_a_last_gop_that_overlaps_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let still = picture(&[]);
    let long = recording(&[(0, 200, vec![still.as_slice(); 60])]);
    let files = listed(
        dir.path(),
        &[(0, still_file(&[0, 2000, 4000])), (4500, long)],
    );
    let report = run(&files, pictures(dir.path(), "")).await.unwrap();
    // The files cover 0 to 16.5 s.
    assert!(
        accounted(&report) >= 15.0,
        "{} {report}",
        accounted(&report)
    );
}

/// The decoder ends early in the last GOP, of 20 s.
#[tokio::test]
async fn the_length_of_what_a_failed_decoder_lost_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let still = picture(&[]);
    let gop = |n: u64| (n * 20_000, 200, vec![still.as_slice(); 100]);
    let list = listed(dir.path(), &[(0, recording(&[gop(0), gop(1)]))]);
    let decoder = pictures_with(dir.path(), "", "exit 3 if ++$n == 110;");
    let report = run(&list, decoder).await.unwrap();
    // 22 s are analysed, 18 s are lost.
    let failed = seconds(&report, "decoder_failed");
    assert!((16..=19).contains(&failed), "{failed} {report}");
}

/// One wrong byte in the time of one GOP of the first file; the second file is good.
#[tokio::test]
async fn a_wrong_time_in_one_file_does_not_cost_the_next_files() {
    let dir = tempfile::tempdir().unwrap();
    let good = still_file(&[0, 2000, 4000]);
    let mut bad = good.clone();
    let last = good.windows(4).rposition(|w| w == b"tfdt").unwrap();
    // The version and flags, then 8 bytes: the time jumps by days.
    bad[last + 4 + 4 + 2] = 1;
    let files = listed(
        dir.path(),
        &[(0, bad), (6000, good.clone()), (12_000, good)],
    );
    let report = run(&files, pictures(dir.path(), "")).await.unwrap();
    let twice = &report["cameras"][0]["shown_twice"];
    assert_eq!(twice, &json!({"count": 0, "seconds": 0}), "{report}");
    assert!(
        report["speed"]["video_s"].as_i64().unwrap() >= 16,
        "{report}"
    );
}

/// Runs with a stop that is set when the decoder starts for the first time.
async fn stopped(dir: &Path, list: &str, body: &str) -> Value {
    let fifo = dir.join("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let ack = dir.join("fifo.ack");
    assert!(Command::new("mkfifo").arg(&ack).status().unwrap().success());
    let once = format!(
        "[ -e '{0}.done' ] || {{ : > '{0}.done'; echo > '{0}'; cat '{0}.ack' > /dev/null; }}\n{body}",
        fifo.display()
    );
    let decoder = launcher(dir, &once);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let waiter = std::thread::spawn(move || {
        std::fs::read(&fifo).unwrap();
        flag.store(true, Ordering::Relaxed);
        // Only now the decoder begins.
        std::fs::write(&ack, "x").unwrap();
    });
    let cameras = file_list(list.as_bytes()).unwrap();
    let report = measure(cameras, decoder, stop).await.unwrap();
    assert_adds_up(&report);
    waiter.join().unwrap();
    report
}

/// The user stops the run while a healthy decoder works: no decoder failed.
#[tokio::test]
async fn a_stop_is_no_failure_of_the_decoder() {
    if !Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        std::io::Write::write_all(&mut std::io::stderr(), b"SKIPPED: ffmpeg cannot be run\n")
            .unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let args: Vec<_> = DECODER_ARGS.iter().map(|arg| format!("'{arg}'")).collect();
    let body = format!(
        "PATH='{}' exec ffmpeg {}",
        std::env::var("PATH").unwrap(),
        args.join(" ")
    );
    let file = write(dir.path(), "1", &recording(&clips(100)));
    let list = format!("a {START} {}\n", file.display());
    let report = stopped(dir.path(), &list, &body).await;
    assert_eq!(report["complete"], false);
    let holes = &report["cameras"][0]["not_played"];
    assert_eq!(holes, &json!({"count": {}, "seconds": {}}), "{report}");
}

/// Cloth moves for 4 minutes without a pause; one frame in the middle is damaged and a warm-up of 25 frames follows,
/// in which nobody can say that it stood still.
#[test]
fn a_damaged_frame_does_not_shorten_the_longest_movement_silently() {
    let (mut mask, mut measures) = (MotionMask::new(), Measures::default());
    let cells = super::measure::place(10, 10);
    let blob = [Blob::for_test(cells, TrackId::for_test(1))];
    for n in 0..1200_u32 {
        let is_warm = (600..625).contains(&n);
        let activity = if is_warm {
            Activity::WarmingUp
        } else {
            Activity::Valid(ValidFrame::for_test(cells, false, &blob, &[]))
        };
        let report = Report {
            frame: n.into(),
            mode: Mode::Day,
            is_plain: false,
            spread: 0,
            is_step_while_settling: false,
            is_repeat: false,
            ended: &[],
            activity,
        };
        let end = mask.observe(&report);
        measures.observe((&report, START + i64::from(n) * 200), n == 600, &mask, end);
    }
    let report = measures.json();
    // `longest_s` is what was seen, up to the damaged frame or after it; that it is not all is told beside it.
    let movement = &report["movement_without_a_pause"];
    assert_eq!(movement["longest_s"], 119, "{movement}");
    assert_eq!(movement["cut_by_unknown_frames"], 2, "{movement}");
    assert_eq!(movement["longest_bridged_s"], 239, "{movement}");
}

/// Slots end on the day of their last frame, also exactly at midnight.
#[test]
fn a_slot_that_ends_at_midnight_belongs_to_the_day_it_was_filmed() {
    const MIDNIGHT: i64 = 1_769_817_600_000;
    let (mut mask, mut measures) = (MotionMask::new(), Measures::default());
    for n in 0..3000_u32 {
        let none = super::measure::nothing();
        let activity = Activity::Valid(ValidFrame::for_test(none, false, &[], &[]));
        let report = Report {
            frame: n.into(),
            mode: Mode::Day,
            is_plain: false,
            spread: 0,
            is_step_while_settling: false,
            is_repeat: false,
            ended: &[],
            activity,
        };
        let end = mask.observe(&report);
        measures.observe(
            (&report, MIDNIGHT - 300_000 + i64::from(n) * 200),
            false,
            &mask,
            end,
        );
    }
    let days = measures.json()["days"].clone();
    assert_eq!(
        (&days[0]["slots"], &days[1]["slots"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(
        (&days[0]["analysed_hours"], &days[1]["analysed_hours"]),
        (&json!(0.08), &json!(0.08))
    );
    assert_eq!(days.as_array().unwrap().len(), 2);
}

/// One day of files that each start 0.6 s late, or early, in small: no warm-up is added and no frame is lost.
#[tokio::test]
async fn files_with_small_steps_between_them_stay_one_video() {
    for step in [2_600_i64, 1_400] {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<_> = (0..20).map(|n| (n * step, still_file(&[0]))).collect();
        let list = listed(dir.path(), &files);
        let report = run(&list, pictures(dir.path(), "")).await.unwrap();
        let frames = json!({"warming_up": 25, "compared": 175});
        assert_eq!(
            report["cameras"][0]["learning"]["frames"], frames,
            "{step} {report}"
        );
    }
}

/// The same from the files: 30 s of movement without a pause, once with one complaint of the decoder in the middle.
#[tokio::test]
async fn a_complaint_of_the_decoder_does_not_cut_a_movement_in_two_silently() {
    let (near, far) = (picture(&[(100, 100)]), picture(&[(106, 100)]));
    let calm = picture(&[]);
    let show = |n: u64| match n {
        0..40 => calm.as_slice(),
        _ if n.is_multiple_of(2) => &near,
        _ => &far,
    };
    let gops: Vec<_> = (0..19)
        .map(|g| (g * 2000, 200, (0..10).map(|n| show(g * 10 + n)).collect()))
        .collect();
    let mut seen = Vec::new();
    for each in ["", "print STDERR qq(damaged\\n) if ++$n == 100;"] {
        let dir = tempfile::tempdir().unwrap();
        let list = listed(dir.path(), &[(0, recording(&gops))]);
        let report = run(&list, pictures_with(dir.path(), "", each))
            .await
            .unwrap();
        seen.push(report["cameras"][0]["learning"]["movement_without_a_pause"].clone());
    }
    let [whole, cut] = seen.try_into().unwrap();
    assert_eq!(whole["longest_s"], 29);
    // It began 3 s after the first warm-up, so it may have gone on since then.
    assert_eq!(whole["cut_by_unknown_frames"], 1);
    assert_eq!(cut["cut_by_unknown_frames"], 2, "{cut}");
    // What was seen is less, and the bridged length is the whole one.
    assert!(cut["longest_s"].as_i64().unwrap() < 20, "{cut}");
    assert_eq!(cut["longest_bridged_s"], whole["longest_bridged_s"]);
    assert_eq!(whole["longest_bridged_s"], 29);
}
