//! `wardenlens analysis replay` through the binary: its arguments, the mask file it writes, and a real decoder in the sandbox.
//!
//! The rule for a missing decoder is that of `analysis_measure_866.rs`. What the judge makes of the pictures is tested in
//! `src/commands/analysis/tests`.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    reason = "test code: helpers outside #[test] fns; panics are failures"
)]

use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use wardenlens_mp4::{Fragment, Sample};

/// Three seconds of moving bars: an init segment, then a fragment per picture, the first one a keyframe.
const CLIP: &[u8] = include_bytes!("../../wardenlens-decode/tests/fixtures/moving.mp4");
/// 2026-01-31T13:45:00Z.
const START: i64 = 1_769_867_100_000;

/// The clip `count` times, as the recorder writes it: one fragment per GOP.
fn recording(count: u64) -> Vec<u8> {
    let first = CLIP.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let mut boxes = &CLIP[first..];
    let mut samples = Vec::new();
    while let Some(head) = boxes.first_chunk::<4>() {
        let size = usize::try_from(u32::from_be_bytes(*head)).unwrap();
        if &boxes[4..8] == b"mdat" {
            samples.push(Sample {
                data: &boxes[8..size],
                duration: 9000,
                is_sync: samples.is_empty(),
            });
        }
        boxes = &boxes[size..];
    }
    assert_eq!(samples.len(), 30);
    let mut file = CLIP[..first].to_vec();
    for n in 0..count {
        let number = u32::try_from(n + 1).unwrap();
        Fragment::write(number, n * 270_000, &samples, &mut file).unwrap();
    }
    file
}

/// A minute of video as the recorder names it, `list`, and `labels` with one event.
fn lab() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join("secret-place/door/2026-01-31");
    std::fs::create_dir_all(&day).unwrap();
    let file = day.join("134500-000.mp4");
    std::fs::write(&file, recording(20)).unwrap();
    let list = format!("door - {}\n", file.display());
    std::fs::write(dir.path().join("list"), list).unwrap();
    let (start, end) = (START + 30_000, START + 33_000);
    let labels =
        json!([{"cam": "door", "event": 5, "start_ms": start, "end_ms": end, "label": "real"}]);
    std::fs::write(dir.path().join("labels"), labels.to_string()).unwrap();
    dir
}

/// Runs it in `dir`. The test runner may leave descriptors open; the launcher refuses them, so they are closed here.
fn replay(dir: &Path, decoder: &Path, arguments: &[&str]) -> Output {
    let close = "for f in /proc/$$/fd/*; do n=${f##*/}; [ $n -gt 2 ] && [ $n -ne 255 ] && eval \"exec $n>&-\"; done; exec \"$@\"";
    let mut command = Command::new("/bin/bash");
    let binary = env!("CARGO_BIN_EXE_wardenlens");
    command.args(["-c", close, "bash", binary]);
    command.args(["analysis", "replay", "--files", "list", "--decoder"]);
    command.arg(decoder).args(arguments);
    command.current_dir(dir).stdin(Stdio::null());
    command.output().unwrap()
}

fn told(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn it_needs_labels_or_a_file_for_the_masks() {
    let dir = lab();
    for arguments in [
        &[][..],
        &["--masks", "m"],
        &["--labels", "labels", "--masks", "m", "--save-masks", "n"],
    ] {
        let out = replay(dir.path(), Path::new("/bin/true"), arguments);
        assert_eq!(out.status.code(), Some(2), "{arguments:?} {}", told(&out));
    }
}

#[test]
fn a_run_that_cannot_start_says_why_and_leaves_nothing() {
    let dir = lab();
    let none = dir.path().join("none");
    for (arguments, why) in [
        (&["--save-masks", "masks"][..], "cannot run the decoder"),
        (
            &["--save-masks", "secret-place/masks"],
            "among the recordings",
        ),
        (&["--labels", "list"], "the labels are not a JSON array"),
        (&["--labels", "nowhere"], "cannot read the labels"),
        (&["--labels", "labels", "--masks", "list"], "no mask file"),
    ] {
        let out = replay(dir.path(), &none, arguments);
        assert_eq!(out.status.code(), Some(1), "{}", told(&out));
        assert!(told(&out).contains(why), "{why}: {}", told(&out));
        assert_eq!(out.stdout, b"");
    }
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["labels", "list", "secret-place"]);
}

/// The minute is too short to learn anything, so the event is shown, whatever the judge finds in the bars.
#[test]
fn a_real_decoder_in_the_sandbox_judges_an_event() {
    let Some(decoder) = std::env::var_os("WARDENLENS_TEST_DECODER") else {
        let is_required = std::env::var_os("WARDENLENS_REQUIRE_DECODER").is_some_and(|v| v == "1");
        assert!(
            !is_required,
            "WARDENLENS_REQUIRE_DECODER=1, but WARDENLENS_TEST_DECODER is not set"
        );
        eprintln!("SKIPPED: WARDENLENS_TEST_DECODER names no static ffmpeg");
        return;
    };
    let dir = lab();
    let arguments = ["--json", "--labels", "labels", "--save-masks", "masks"];
    let out = replay(dir.path(), Path::new(&decoder), &arguments);
    assert!(out.status.success(), "{}", told(&out));
    let text = String::from_utf8(out.stdout).unwrap();
    let report: Value = serde_json::from_str(&text).unwrap();
    let event = &report["cameras"][0]["each_event"][0];
    assert_eq!(event["result"], "shown", "{text}");
    assert!(!text.contains("secret-place"), "{text}");
    assert!(dir.path().join("masks").exists());
}
