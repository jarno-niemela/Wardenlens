//! Whole runs with decoders that are scripts, and with the system's ffmpeg if there is one.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use wardenlens_core::live::LiveFragment;
use wardenlens_decode::{DECODER_ARGS, DecoderCommand, FRAME_BYTES};

use super::super::reader::{Gop, Hole, Piece};
use super::super::{Losses, MeasureError, measure};
use super::{START, clips, recording, write};

/// A launcher that is a shell script. Written by a child process, see #697.
fn launcher(dir: &Path, body: &str) -> DecoderCommand {
    let path = dir.join("launcher");
    let mut child = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    write!(stdin, "#!/bin/sh\n{body}\n").unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    DecoderCommand::new(path, "/fake/decoder").unwrap()
}

async fn run(dir: &Path, list: &str, decoder: DecoderCommand) -> Result<Value, MeasureError> {
    let list = write(dir, "list", list.as_bytes());
    measure(&list, decoder, Arc::new(AtomicBool::new(false))).await
}

/// A picture as the analysis gets it, sent as it is in place of H.264: a grey room with a dark square per place.
fn picture(squares: &[(usize, usize)]) -> Vec<u8> {
    let mut frame = vec![128_u8; FRAME_BYTES];
    for &(left, top) in squares {
        for row in top..top + 20 {
            frame[row * 320 + left..][..20].fill(30);
        }
    }
    let mut sample = u32::try_from(FRAME_BYTES).unwrap().to_be_bytes().to_vec();
    sample.append(&mut frame);
    sample
}

/// The decoder of [`picture`]s: one frame out for each fragment in. `first` is shell that runs before.
fn pictures(dir: &Path, first: &str) -> DecoderCommand {
    pictures_with(dir, first, "")
}

/// The same with Perl that runs before each frame.
fn pictures_with(dir: &Path, first: &str, each: &str) -> DecoderCommand {
    let init = super::clip().0.len();
    let one = recording(&[(0, 200, vec![&picture(&[])])]).len();
    let head = one - init - FRAME_BYTES;
    launcher(
        dir,
        &format!(
            "{first}\nexec perl -e '$| = 1; read STDIN, $x, {init}; while (read(STDIN, $x, {head}) == {head}) {{ read STDIN, $x, {FRAME_BYTES}; {each} print $x; }}'"
        ),
    )
}

/// The files of a scene in minutes, and what is in each picture (`tick` is its number in the minute, 5 per second).
fn scene<'a>(
    dir: &Path,
    minutes: u64,
    seconds: u64,
    show: impl Fn(u64, u64) -> &'a [u8],
) -> String {
    let mut list = String::new();
    for minute in 0..minutes {
        let gop = |second: u64| {
            let frames = (0..10).map(|n| show(minute, second * 5 + n));
            (second * 1000, 200, frames.collect())
        };
        let gops: Vec<_> = (0..seconds / 2).map(|n| gop(n * 2)).collect();
        let path = write(dir, &format!("{minute}.mp4"), &recording(&gops));
        let start = START + i64::try_from(minute * seconds).unwrap() * 1000;
        writeln!(list, "door {start} {}", path.display()).unwrap();
    }
    list
}

/// ADR 0017 section 10 in small, from the files to the report: 40 s in two files, with cloth that moves for a second in each
/// and somebody who walks through the picture.
#[tokio::test]
async fn a_scene_from_the_files_to_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let (calm, near) = (picture(&[]), picture(&[(100, 100)]));
    let far = picture(&[(106, 100)]);
    let walk: Vec<_> = (0..30).map(|n| picture(&[(10 + n * 8, 160)])).collect();
    let list = scene(dir.path(), 2, 20, |minute, tick| match (minute, tick) {
        (_, 40..44) if tick % 2 == 0 => &near,
        (_, 40..44) => &far,
        (1, 0..30) => &walk[usize::try_from(tick).unwrap()],
        _ => &calm,
    });
    let report = run(dir.path(), &list, pictures(dir.path(), ""))
        .await
        .unwrap();
    assert_eq!(report["complete"], true);
    assert_eq!(report["speed"]["video_s"], 40);
    let camera = &report["cameras"][0];
    assert_eq!(camera["camera"], "door");
    assert_eq!(camera["files"], 2);
    assert_eq!(camera["not_played"], json!({"count": {}, "seconds": {}}));
    let learning = &camera["learning"];
    // One warm-up of 5 s only: nothing in the replay looks like a gap.
    let frames = json!({"warming_up": 25, "compared": 175});
    assert_eq!(learning["frames"], frames);
    // The cloth 8 s after the start; then the person, and 2 s later the cloth again, as one.
    let movement = &learning["movement_without_a_pause"];
    let lengths = json!({"under_10_s": 2});
    assert_eq!(movement["lengths"], lengths);
    assert_eq!(learning["first_frame"], "2026-01-31T13:45:00Z");
    assert_eq!(learning["last_frame"], "2026-01-31T13:45:39Z");
    // Names and counts only.
    let text = report.to_string();
    let place = dir.path().to_str().unwrap();
    assert!(!text.contains(place) && !text.contains(".mp4"), "{text}");
}

/// 11 minutes: a slot in which the cloth is seen often enough to learn it, and a slot in which only somebody passes.
#[tokio::test]
#[ignore = "3300 frames take over a minute of CPU without optimisation; run it with --release"]
async fn two_slots_from_the_files_to_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let (calm, near) = (picture(&[]), picture(&[(100, 100)]));
    let far = picture(&[(106, 100)]);
    let walk: Vec<_> = (0..30).map(|n| picture(&[(10 + n * 8, 160)])).collect();
    let list = scene(dir.path(), 11, 60, |minute, tick| match (minute, tick) {
        (0..5, _) if (50..60).contains(&(tick % 100)) && tick % 2 == 0 => &near,
        (0..5, _) if (50..60).contains(&(tick % 100)) => &far,
        (7, 0..30) => &walk[usize::try_from(tick).unwrap()],
        _ => &calm,
    });
    let report = run(dir.path(), &list, pictures(dir.path(), ""))
        .await
        .unwrap();
    let learning = &report["cameras"][0]["learning"];
    let frames = json!({"warming_up": 25, "compared": 3275});
    assert_eq!(learning["frames"], frames);
    let slots = &learning["slots_of_5_min"];
    let row = json!({"seen": 2, "trained": 1, "trained_share": 0.5});
    assert_eq!(slots["all"], row);
    let causes = json!({"too_little_motion": 1});
    assert_eq!(slots["untrained_by_cause"], causes);
    let movements = &learning["movement_without_a_pause"]["lengths"];
    assert_eq!(movements, &json!({"under_10_s": 16}));
}

/// Two good minutes with one lost file between them.
#[tokio::test]
async fn a_lost_file_is_told_and_the_video_after_it_is_measured() {
    let dir = tempfile::tempdir().unwrap();
    let still = picture(&[]);
    let gops: Vec<_> = (0..10)
        .map(|n| (n * 2000, 200, vec![still.as_slice(); 10]))
        .collect();
    let good = write(dir.path(), "good", &recording(&gops));
    let list = format!(
        "a {START} {good}\na {} /nowhere/lost.mp4\na {} {good}\nb {START} /nowhere/lost.mp4\n",
        START + 20_000,
        START + 40_000,
        good = good.display(),
    );
    let report = run(dir.path(), &list, pictures(dir.path(), ""))
        .await
        .unwrap();
    let [a, b] = [0, 1].map(|n| report["cameras"][n].clone());
    let hole = json!({"count": {"missing_file": 1}, "seconds": {"missing_file": 20}});
    assert_eq!(a["not_played"], hole);
    // A warm-up of 5 s after each start.
    let frames = json!({"warming_up": 50, "compared": 150});
    assert_eq!(a["learning"]["frames"], frames);
    let hole = json!({"count": {"missing_file": 1}, "seconds": {"missing_file": 0}});
    assert_eq!(b["not_played"], hole);
    assert_eq!(b["learning"]["frames"], json!({}));
    assert!(!report.to_string().contains("nowhere"), "{report}");
}

/// Another picture size needs a new decoder, and the background is learned again.
#[tokio::test]
async fn a_new_parameter_set_starts_a_new_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let still = picture(&[]);
    let gop = |n: u64| (n * 2000, 200, vec![still.as_slice(); 10]);
    let first = recording(&[0, 1, 2, 3].map(gop));
    let mut second = first.clone();
    // The level in the avcC.
    let avcc = first.windows(4).position(|w| w == b"avcC").unwrap();
    second[avcc + 7] = 0x1f;
    let files = [("1", first), ("2", second)];
    let [one, two] = files.map(|(name, file)| write(dir.path(), name, &file));
    let (one, two, next) = (one.display(), two.display(), START + 8000);
    let list = format!("a {START} {one}\na {next} {two}\n");
    let report = run(dir.path(), &list, pictures(dir.path(), "")).await;
    let camera = report.unwrap()["cameras"][0].clone();
    assert_eq!(camera["not_played"], json!({"count": {}, "seconds": {}}));
    let frames = json!({"warming_up": 50, "compared": 30});
    assert_eq!(camera["learning"]["frames"], frames);
}

/// After a failure the next decoder starts at a keyframe. The video before it is lost, and is told as one hole.
#[test]
fn a_new_decoder_starts_at_a_keyframe() {
    let gop = |at: i64, is_sync: bool| {
        let picture = LiveFragment::new(0, 0, 9000, is_sync, Vec::new().into());
        Piece::Gop(Gop {
            is_new: false,
            init: Vec::new(),
            pictures: vec![(at, picture)],
        })
    };
    let mut losses = Losses {
        broken: Some(1000),
        ..Losses::default()
    };
    assert!(losses.pass(gop(3000, false)).is_none());
    assert!(losses.pass(gop(5000, true)).is_some());
    // Without a failure the recorder may go on with any picture.
    assert!(losses.pass(gop(7000, false)).is_some());
    let hole = |from, to, why| Hole { from, to, why };
    // Other lost video ends the hole of the decoder too.
    losses.broken = Some(8000);
    assert!(losses.pass(Piece::Hole(hole(9000, 9500, "gap"))).is_none());
    let expected = vec![
        hole(1000, 5000, "decoder_failed"),
        hole(8000, 9000, "decoder_failed"),
        hole(9000, 9500, "gap"),
    ];
    assert_eq!(losses.finish(), expected);
}

/// The decoder complains about one picture, on time. The mark on the frame starts the warm-up again, as in the service.
#[tokio::test]
async fn damaged_video_is_told_and_starts_a_warm_up() {
    let dir = tempfile::tempdir().unwrap();
    let still = picture(&[]);
    let gop = |n: u64| (n * 2000, 200, vec![still.as_slice(); 10]);
    let gops: Vec<_> = (0..10).map(gop).collect();
    let path = write(dir.path(), "1", &recording(&gops));
    let list = format!("a {START} {}\n", path.display());
    let decoder = pictures_with(dir.path(), "", "print STDERR qq(damaged\\n) if ++$n == 40;");
    let report = run(dir.path(), &list, decoder).await.unwrap();
    let frames = &report["cameras"][0]["learning"]["frames"];
    let count = |name: &str| frames[name].as_u64().unwrap();
    // For how long the mark stays depends on how much video was fed by then.
    assert!((1..=20).contains(&count("damaged")), "{frames}");
    // The last frame with the mark is the first of the second warm-up.
    assert_eq!(count("warming_up"), 49, "{frames}");
    assert_eq!(count("damaged") + count("compared"), 51, "{frames}");
}

/// A decoder that says nothing about its video and ends well, and one that ends at once. Neither is silent in the report.
#[tokio::test]
async fn video_that_the_decoder_does_not_decode_is_told() {
    for (body, count) in [("cat > /dev/null; exit 0", 1), ("exit 3", 2)] {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "1", &recording(&clips(2)));
        let list = format!("a {START} {}\n", path.display());
        let decoder = launcher(dir.path(), body);
        let report = run(dir.path(), &list, decoder).await.unwrap();
        let holes = report["cameras"][0]["not_played"].clone();
        assert_eq!(holes["count"], json!({"decoder_failed": count}), "{body}");
    }
}

#[tokio::test]
async fn a_decoder_that_cannot_run_ends_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "1", &recording(&clips(1)));
    let list = format!("a {START} {}\n", path.display());
    let missing = DecoderCommand::new(dir.path().join("none"), "/fake/decoder").unwrap();
    let ended = run(dir.path(), &list, missing).await;
    assert!(matches!(ended, Err(MeasureError::Decoder(_))), "{ended:?}");
}

/// After days of video, a decoder that can no longer be started must not cost the report of what was measured.
#[tokio::test]
async fn a_decoder_that_can_no_longer_run_leaves_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let still = picture(&[]);
    let gop = |n: u64| (n * 2000, 200, vec![still.as_slice(); 10]);
    let path = write(dir.path(), "1", &recording(&[0, 1, 2, 3].map(gop)));
    let (path, second) = (path.display(), START + 20_000);
    let list = format!("a {START} {path}\na {second} {path}\n");
    let decoder = pictures(dir.path(), r#"rm "$0""#);
    let report = run(dir.path(), &list, decoder).await.unwrap();
    let holes = &report["cameras"][0]["not_played"];
    assert_eq!(report["speed"]["video_s"], 8);
    assert_eq!(holes["seconds"]["gap"], 12);
    // 4 GOPs up to their last picture.
    assert_eq!(holes["seconds"]["decoder_failed"], 7, "{holes}");
}

#[tokio::test]
async fn a_run_that_was_stopped_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "1", &recording(&clips(1)));
    let list = format!("a {START} {}\n", path.display());
    let list = write(dir.path(), "list", list.as_bytes());
    let stop = Arc::new(AtomicBool::new(true));
    let report = measure(&list, launcher(dir.path(), "exit 3"), stop);
    let report = report.await.unwrap();
    assert_eq!(report["complete"], false);
    assert_eq!(report["cameras"][0]["learning"]["frames"], json!({}));
}

/// Real H.264, much faster than it was filmed: no frame is lost and none looks late.
#[tokio::test]
async fn a_real_decoder_keeps_up_without_a_gap() {
    let found = Command::new("ffmpeg").arg("-version").output();
    if !found.is_ok_and(|out| out.status.success()) {
        let is_required = std::env::var_os("WARDENLENS_REQUIRE_DECODER").is_some_and(|v| v == "1");
        assert!(
            !is_required,
            "WARDENLENS_REQUIRE_DECODER=1, but ffmpeg cannot be run"
        );
        writeln!(std::io::stderr(), "SKIPPED: ffmpeg cannot be run").unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let args: Vec<_> = DECODER_ARGS.iter().map(|arg| format!("'{arg}'")).collect();
    let path = std::env::var("PATH").unwrap();
    let body = format!("PATH='{path}' exec ffmpeg {}", args.join(" "));
    let decoder = launcher(dir.path(), &body);
    let file = write(dir.path(), "1", &recording(&clips(6)));
    let (file, second) = (file.display(), START + 18_000);
    let list = format!(
        "a {START} {file}
a {second} {file}
"
    );
    let report = run(dir.path(), &list, decoder).await.unwrap();
    let camera = &report["cameras"][0];
    assert_eq!(camera["not_played"], json!({"count": {}, "seconds": {}}));
    let frames = &camera["learning"]["frames"];
    assert_eq!(frames["warming_up"], 25, "{frames}");
    assert_eq!(frames.get("damaged"), None, "{frames}");
    assert_eq!(report["speed"]["video_s"], 36);
}
