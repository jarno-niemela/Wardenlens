//! Attacks on the sandbox of `wardenlens decode-child` (ADR 0017 section 2): the whole call table, and many decoders at once.
//!
//! Like `decode_child_816.rs`: skipped with a message where the kernel has no Landlock ABI 6 or the C compiler cannot link statically.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![expect(
    clippy::unwrap_used,
    clippy::print_stderr,
    reason = "test code: helpers outside #[test] fns; panics are failures"
)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const BINARY: &str = env!("CARGO_BIN_EXE_wardenlens");
/// A hang guard only (TEST-5 (a)).
const GUARD: std::time::Duration = std::time::Duration::from_secs(60);

struct Guarded(Child);

impl Drop for Guarded {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn skip(reason: &str) {
    let required = std::env::var_os("WARDENLENS_REQUIRE_SANDBOX").is_some_and(|v| v == "1");
    assert!(!required, "WARDENLENS_REQUIRE_SANDBOX=1, but {reason}");
    eprintln!("SKIPPED: {reason}");
}

/// Why this machine cannot have the sandbox, asked without the code under test.
fn missing_here() -> Option<&'static str> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let release = read("/proc/sys/kernel/osrelease");
    let mut numbers = release.split(['.', '-']).map(|n| n.trim().parse::<u32>());
    let version = match (numbers.next(), numbers.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor),
        _ => (0, 0),
    };
    let modules = read("/sys/kernel/security/lsm");
    if version < (6, 12) || (!modules.is_empty() && !modules.contains("landlock")) {
        return Some("the kernel has no landlock abi 6");
    }
    rustix::process::geteuid()
        .is_root()
        .then_some("root is refused by design")
}

fn compile(dir: &Path, source: &str) -> Option<PathBuf> {
    if let Some(reason) = missing_here() {
        skip(reason);
        return None;
    }
    let cc = |from: &Path, to: &Path| {
        Command::new("cc")
            .args(["-static", "-O1", "-pthread", "-o"])
            .args([to, from])
            .output()
    };
    let empty = dir.join("empty.c");
    std::fs::write(&empty, "int main(void) { return 0; }\n").unwrap();
    if !cc(&empty, &dir.join("empty")).is_ok_and(|o| o.status.success()) {
        skip("cc cannot link statically");
        return None;
    }
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/decode_child")
        .join(source);
    let to = dir.join("program");
    let out = cc(&from, &to).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(to)
}

/// The real launcher, without the descriptors that a test runner may leave open.
fn start(program: &Path) -> Guarded {
    let close = r#"for f in /proc/$$/fd/*; do n=${f##*/}; [ $n -gt 2 ] && [ $n -ne 255 ] && eval "exec $n>&-"; done; exec "$@""#;
    Guarded(
        Command::new("/bin/bash")
            .args(["-c", close, "bash", BINARY, "decode-child"])
            .arg(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // As in the service. The launcher may not write files, so its message to a regular file would kill it.
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    )
}

/// Aborts the test process if the value is not dropped in time.
fn guard() -> std::sync::mpsc::Sender<()> {
    let (alive, watched) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if watched.recv_timeout(GUARD) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("a sandboxed program took over {GUARD:?}");
            std::process::abort();
        }
    });
    alive
}

/// The probe of `decode_child_816.rs` tries named ways out; this tries the whole table, so a wrong number in the pass-list cannot hide.
#[test]
fn every_call_outside_the_pass_list_is_refused_and_the_32_bit_gate_kills() {
    let dir = tempfile::tempdir().unwrap();
    let Some(program) = compile(dir.path(), "sweep.c") else {
        return;
    };
    let _alive = guard();
    let mut child = start(&program);
    let mut out = BufReader::new(child.0.stdout.take().unwrap()).lines();
    let mut seen = Vec::new();
    loop {
        let line = out.next().expect("it ended early").unwrap();
        if line == "ready" {
            break;
        }
        seen.push(line);
    }
    // 991 calls, 1024 of x32, 2 * 2046 of fcntl, 4096 of prctl, 63 of clone, 32 of prlimit64.
    assert_eq!(seen, ["tried 10298"]);
    child.0.stdin.take().unwrap().write_all(b"x").unwrap();
    let status = child.0.wait().unwrap();
    assert!(out.next().is_none(), "the 32-bit gate is open");
    // SIGSYS from the filter, or SIGSEGV where the kernel has no 32-bit gate.
    assert!(matches!(status.signal(), Some(31 | 11)), "{status:?}");
}

/// The task limit is what this user runs now plus 256, counted before any of the decoders has its threads.
#[test]
fn twelve_decoders_that_start_together_all_get_their_threads() {
    let dir = tempfile::tempdir().unwrap();
    let Some(program) = compile(dir.path(), "threads.c") else {
        return;
    };
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _alive = guard();
    let answers = start_together(&program, 12).1;
    assert!(answers.iter().all(|a| a == "ok"), "{answers:?}");
}

/// The tests that count tasks would take each other's room.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Decoders that all count before any has its threads, and whether each got them.
fn start_together(program: &Path, count: usize) -> (Vec<Guarded>, Vec<String>) {
    let mut children: Vec<_> = (0..count).map(|_| start(program)).collect();
    for child in &mut children {
        let mut ready = [0_u8; 1];
        let out = child.0.stdout.as_mut().unwrap();
        out.read_exact(&mut ready).unwrap();
    }
    let mut answers = Vec::new();
    for child in &mut children {
        child.0.stdin.as_mut().unwrap().write_all(b"x").unwrap();
        let mut answer = [0_u8; 2];
        let out = child.0.stdout.as_mut().unwrap();
        out.read_exact(&mut answer).unwrap();
        answers.push(String::from_utf8_lossy(&answer).into_owned());
    }
    (children, answers)
}

/// More decoders at once than the margin holds (300 threads for 256 places). Those without room end and are started again, as the supervisor does it
/// after a second; the new ones count the others, so all have room soon. How many fail at first depends on what else this user runs.
#[test]
fn decoders_that_found_no_room_have_it_at_a_later_start() {
    let dir = tempfile::tempdir().unwrap();
    let Some(program) = compile(dir.path(), "threads.c") else {
        return;
    };
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _alive = guard();
    let mut running = Vec::new();
    let mut missing = 30;
    for round in 0..5 {
        let (children, answers) = start_together(&program, missing);
        eprintln!("round {round}: {missing} started, {answers:?}");
        running.extend(
            children
                .into_iter()
                .zip(&answers)
                .filter_map(|(child, answer)| (answer == "ok").then_some(child)),
        );
        missing = 30 - running.len();
        if missing == 0 {
            return;
        }
    }
    panic!("{missing} decoders never got their threads");
}

/// The path is there but leads nowhere: that is neither a missing file nor a missing sandbox.
#[test]
fn a_program_that_cannot_be_opened_is_not_executed() {
    if let Some(reason) = missing_here() {
        skip(reason);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ffmpeg");
    std::os::unix::fs::symlink(&path, &path).unwrap();
    assert_eq!(start(&path).0.wait().unwrap().code(), Some(122));
}

/// The file is missing, whichever part of its path is.
#[test]
fn a_program_below_a_file_is_reported_as_missing() {
    if let Some(reason) = missing_here() {
        skip(reason);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), "").unwrap();
    let mut child = start(&dir.path().join("file/ffmpeg"));
    assert_eq!(child.0.wait().unwrap().code(), Some(121));
}
