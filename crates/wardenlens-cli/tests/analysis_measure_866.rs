//! `wardenlens analysis measure` through the binary, with the launcher and the sandbox of the service.
//!
//! The decoder in the sandbox must be static. `WARDENLENS_TEST_DECODER` names a static ffmpeg (absolute path, built as ADR 0017 section 2 says);
//! without it the test that needs one prints `SKIPPED`, or fails with `WARDENLENS_REQUIRE_DECODER=1`. What the analysis makes of the frames is tested
//! in `src/commands/analysis/tests`.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    reason = "test code: helpers outside #[test] fns; panics are failures"
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wardenlens_mp4::{Fragment, Sample};

/// Three seconds of moving bars: an init segment, then a fragment per picture, the first one a keyframe.
const CLIP: &[u8] = include_bytes!("../../wardenlens-decode/tests/fixtures/moving.mp4");
const GUARD: Duration = Duration::from_secs(60);

/// Killed and reaped on every way out of a test.
struct Guarded(Child);

impl Drop for Guarded {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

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

/// A directory with the recording of a minute, as the recorder names it, and its list.
fn lab() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join("secret-place/2026-01-31");
    std::fs::create_dir_all(&day).unwrap();
    let file = day.join("134500-000.mp4");
    std::fs::write(&file, recording(20)).unwrap();
    let list = dir.path().join("list");
    std::fs::write(&list, format!("door - {}\n", file.display())).unwrap();
    (dir, list)
}

/// The binary. The test runner may leave descriptors open; the launcher refuses them, so they are closed here.
fn wardenlens() -> Command {
    let close = "for f in /proc/$$/fd/*; do n=${f##*/}; [ $n -gt 2 ] && [ $n -ne 255 ] && eval \"exec $n>&-\"; done; exec \"$@\"";
    let mut command = Command::new("/bin/bash");
    let binary = env!("CARGO_BIN_EXE_wardenlens");
    command
        .args(["-c", close, "bash", binary])
        .stdin(Stdio::null());
    command
}

fn measure(list: &Path, decoder: &Path) -> Command {
    let mut command = wardenlens();
    command.args(["analysis", "measure", "--json", "--files"]);
    command.arg(list).arg("--decoder").arg(decoder);
    command
}

fn skip(reason: &str) {
    let is_required = std::env::var_os("WARDENLENS_REQUIRE_SANDBOX").is_some_and(|v| v == "1");
    assert!(!is_required, "WARDENLENS_REQUIRE_SANDBOX=1, but {reason}");
    eprintln!("SKIPPED: {reason}");
}

fn told(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn without_a_decoder_it_fails_and_says_so() {
    let (dir, list) = lab();
    let out = measure(&list, &dir.path().join("none")).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", told(&out));
    assert!(
        told(&out).contains("cannot run the decoder"),
        "{}",
        told(&out)
    );
    assert_eq!(out.stdout, b"");
}

#[test]
fn a_wrong_list_or_argument_fails() {
    let (dir, list) = lab();
    std::fs::write(&list, "10.0.0.1 - x\n").unwrap();
    let out = measure(&list, Path::new("/bin/true")).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        told(&out).contains("line 1 of the file list"),
        "{}",
        told(&out)
    );
    let missing = dir.path().join("none");
    let out = measure(&missing, Path::new("/bin/true")).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        told(&out).contains("cannot read the file list"),
        "{}",
        told(&out)
    );
    let relative = measure(&list, Path::new("ffmpeg")).output().unwrap();
    assert_eq!(relative.status.code(), Some(1), "{}", told(&relative));
}

/// A static program that waits and gives nothing. `None` where the compiler cannot make one: then the test is skipped by the rule of
/// `decode_child_816.rs`.
fn silent_decoder(dir: &Path) -> Option<PathBuf> {
    let (source, program) = (dir.join("silent.c"), dir.join("silent"));
    let text = "#include <unistd.h>\nint main(void) { char x[4096]; while (read(0, x, sizeof x) > 0) {} return 0; }\n";
    std::fs::write(&source, text).unwrap();
    let cc = Command::new("cc")
        .args(["-static", "-o"])
        .args([&program, &source])
        .output();
    if cc.is_ok_and(|out| out.status.success()) {
        return Some(program);
    }
    skip("cc cannot link statically");
    None
}

/// A decoder that gives nothing slows the run to the pace of the video, so it is still going when the signal comes: once
/// from `kill`, and once from Ctrl-C in a terminal, which the decoder gets too.
#[test]
fn a_signal_ends_the_run_with_the_report_so_far() {
    use rustix::process::Signal;
    for (to_group, signal) in [(false, Signal::TERM), (true, Signal::INT)] {
        ends_by(to_group, signal);
    }
}

fn ends_by(to_group: bool, signal: rustix::process::Signal) {
    let (dir, list) = lab();
    let Some(silent) = silent_decoder(dir.path()) else {
        return;
    };
    let probe = wardenlens()
        .arg("decode-child")
        .arg(&silent)
        .output()
        .unwrap();
    if probe.status.code() == Some(120) {
        skip("the kernel has no sandbox for the decoder");
        return;
    }
    let child = std::os::unix::process::CommandExt::process_group(&mut measure(&list, &silent), 0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child = Guarded(child);
    let pid = child.0.id();
    let children = format!("/proc/{pid}/task/{pid}/children");
    let started = Instant::now();
    // The decoder is a child of the run, so the signals are handled by then.
    while std::fs::read_to_string(&children).unwrap().is_empty() {
        assert!(started.elapsed() < GUARD, "no decoder was started");
        assert!(child.0.try_wait().unwrap().is_none(), "it ended early");
        std::thread::sleep(Duration::from_millis(5));
    }
    let pid = rustix::process::Pid::from_child(&child.0);
    if to_group {
        rustix::process::kill_process_group(pid, signal).unwrap();
    } else {
        rustix::process::kill_process(pid, signal).unwrap();
    }
    let mut text = String::new();
    std::io::Read::read_to_string(child.0.stdout.as_mut().unwrap(), &mut text).unwrap();
    assert_eq!(child.0.wait().unwrap().code(), Some(1));
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["complete"], false, "{text}");
    let camera = &report["cameras"][0];
    assert_eq!(camera["camera"], "door");
    // The user ended it, so no decoder has failed.
    let nothing = json!({"count": {}, "seconds": {}});
    assert_eq!(camera["not_played"], nothing, "{text}");
}

/// The list can come from a pipe. A signal ends the wait for it, as for any program. Not SIGINT here: a shell that runs the
/// tests in the background lets them ignore it.
#[test]
fn a_signal_ends_the_wait_for_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("list");
    assert!(
        Command::new("mkfifo")
            .arg(&list)
            .status()
            .unwrap()
            .success()
    );
    let child = measure(&list, Path::new("/bin/true")).spawn().unwrap();
    let mut child = Guarded(child);
    // It opens once the program does.
    let _pipe = std::fs::File::options().write(true).open(&list).unwrap();
    let pid = rustix::process::Pid::from_child(&child.0);
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(started.elapsed() < GUARD, "it does not end");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(15)
    );
}

/// A file name can hold the codes that control a terminal. The log shows it, but not them.
#[test]
fn a_control_character_in_a_name_does_not_reach_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("list");
    let file = dir.path().join("a\u{1b}]0;title\u{7}\u{9b}b.mp4");
    std::fs::write(&list, format!("door 1769867100000 {}\n", file.display())).unwrap();
    let out = measure(&list, Path::new("/bin/true")).output().unwrap();
    assert!(out.status.success(), "{}", told(&out));
    let log = told(&out);
    assert!(
        log.contains("missing_file") && log.contains("]0;title"),
        "{log:?}"
    );
    assert!(!log.chars().any(|c| c.is_control() && c != '\n'), "{log:?}");
}

#[test]
fn a_real_decoder_in_the_sandbox_measures_a_minute() {
    let Some(decoder) = std::env::var_os("WARDENLENS_TEST_DECODER") else {
        let is_required = std::env::var_os("WARDENLENS_REQUIRE_DECODER").is_some_and(|v| v == "1");
        assert!(
            !is_required,
            "WARDENLENS_REQUIRE_DECODER=1, but WARDENLENS_TEST_DECODER is not set"
        );
        eprintln!("SKIPPED: WARDENLENS_TEST_DECODER names no static ffmpeg");
        return;
    };
    let (_dir, list) = lab();
    let out = measure(&list, Path::new(&decoder)).output().unwrap();
    assert!(out.status.success(), "{}", told(&out));
    let text = String::from_utf8(out.stdout).unwrap();
    let report: Value = serde_json::from_str(&text).unwrap();
    let camera = &report["cameras"][0];
    assert_eq!(report["complete"], true);
    assert_eq!(report["speed"]["video_s"], 60);
    assert_eq!(camera["not_played"], json!({"count": {}, "seconds": {}}));
    assert_eq!(camera["learning"]["frames"]["warming_up"], 25, "{text}");
    assert_eq!(camera["learning"]["first_frame"], "2026-01-31T13:45:00Z");
    assert!(!text.contains("secret-place"), "{text}");
}
