//! Unit tests of `procfs`.

use super::*;
use std::process::{Child, Command, Stdio};

const STAT_TAIL: &str = "S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 777 20 21";

#[test]
fn start_time_is_field_22() {
    // Fields 3..=21 are 19 values, field 22 follows: 777 here.
    assert_eq!(
        parse_start_time(&format!("1234 (bash) {STAT_TAIL}")),
        Some(777)
    );
}

#[test]
fn start_time_survives_a_command_name_with_spaces_and_parentheses() {
    for comm in [
        "a b",
        "x) S 1 2 (y",
        ") ",
        "(",
        "))((",
        "a
b",
        "",
    ] {
        let line = format!("42 ({comm}) {STAT_TAIL}");
        assert_eq!(parse_start_time(&line), Some(777), "comm {comm:?}");
    }
}

#[test]
fn start_time_refuses_malformed_lines() {
    for bad in [
        "",
        "no parens 1 2 3",
        "1 (x)",
        "1 (x) S 1 2 3",
        "1 (x) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 notanumber 20",
        "1 (x) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 -5 20",
    ] {
        assert_eq!(parse_start_time(bad), None, "{bad:?}");
    }
}

#[test]
fn start_time_of_this_process_reads_and_a_missing_pid_is_not_found() {
    assert!(start_time(std::process::id()).unwrap() > 0);
    // pid_max is 4194304 at most; the kernel never hands out pid u32::MAX.
    let err = start_time(u32::MAX).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn cmdline_split_drops_only_the_trailing_empty_element() {
    assert_eq!(split_cmdline(b"a\0b\0"), [b"a".as_slice(), b"b".as_slice()]);
    assert_eq!(
        split_cmdline(b"a\0\0b\0"),
        [b"a".as_slice(), b"".as_slice(), b"b".as_slice()]
    );
    assert_eq!(split_cmdline(b"a"), [b"a".as_slice()]);
    assert!(split_cmdline(b"").is_empty());
}

#[test]
fn this_process_cmdline_is_readable_and_split() {
    let raw = read_cmdline_capped(std::process::id(), CMDLINE_CAP).unwrap();
    assert!(!split_cmdline(&raw).is_empty());
}

/// A process whose command line names `dir`, alive until the guard is dropped. `read` blocks on the
/// piped stdin (no child process is left behind), and the guard kills and reaps it even when a test
/// fails.
///
/// `start` returns only once the shell has **run** (it prints a line first). `spawn` returning is not
/// enough: the kernel publishes a new image's argument area (`/proc/<pid>/cmdline`) after the
/// close-on-exec descriptors that release `spawn` are closed, so for an instant a just-spawned child
/// reads as an empty command line, and a scan in that window misses it (#646). Once the shell is
/// executing, the arguments are in place; the wait is on that line, not on time.
struct Namer(Child);

impl Namer {
    fn start(dir: &Path) -> Self {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("echo up; read x")
            .arg(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // The guard exists before the wait, so a failed wait still kills and reaps the child.
        let stdout = child.stdout.take().unwrap();
        let namer = Self(child);
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut line).unwrap();
        assert_eq!(line, "up\n", "the shell never reported that it was running");
        namer
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn end(mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Namer {
    fn drop(&mut self) {
        // A test that ended early must not leave the process behind; it may already be reaped.
        let _kill = self.0.kill();
        let _reap = self.0.wait();
    }
}

/// A directory name no other test or run uses.
fn unique_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().join("wl-e2e-1234567-abcdefgh");
    (t, d)
}

#[test]
fn scan_finds_a_process_naming_the_directory_and_not_when_it_is_gone() {
    let (_keep, dir) = unique_dir();
    assert!(pids_naming(&dir).unwrap().is_empty());
    let namer = Namer::start(&dir);
    assert_eq!(pids_naming(&dir).unwrap(), [namer.pid()]);
    namer.end();
    assert!(pids_naming(&dir).unwrap().is_empty());
}

#[test]
fn scan_with_an_empty_directory_name_matches_nothing() {
    // An empty needle is contained in every command line; it must not name every process.
    assert!(pids_naming(Path::new("")).unwrap().is_empty());
}

#[test]
fn scan_ignores_a_process_naming_a_different_directory() {
    let (_keep, dir) = unique_dir();
    let namer = Namer::start(&dir);
    let other = dir.with_file_name("wl-e2e-7654321-hgfedcba");
    assert!(pids_naming(&other).unwrap().is_empty());
    namer.end();
}

#[test]
fn scan_skips_non_numeric_entries_and_unreadable_cmdlines() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("self")).unwrap();
    std::fs::create_dir(root.path().join("12")).unwrap(); // no cmdline file: NotFound
    let named = root.path().join("34");
    std::fs::create_dir(&named).unwrap();
    std::fs::write(
        named.join("cmdline"),
        b"chrome\0--user-data-dir=/x/y/profile\0",
    )
    .unwrap();
    let got = pids_naming_in(root.path(), Path::new("/x/y"), own_uid()).unwrap();
    assert_eq!(got, [34]);
    // A process directory owned by another user is not counted.
    let other = pids_naming_in(root.path(), Path::new("/x/y"), own_uid() + 1).unwrap();
    assert!(
        other.is_empty(),
        "another user's process was counted: {other:?}"
    );
}

fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[tokio::test(start_paused = true)]
async fn wait_reports_the_survivors_when_the_guard_expires() {
    let (_keep, dir) = unique_dir();
    let namer = Namer::start(&dir);
    let left = wait_until_unnamed(&dir, Duration::from_secs(5), Duration::from_millis(50))
        .await
        .unwrap();
    assert_eq!(left, [namer.pid()]);
}

#[tokio::test(start_paused = true)]
async fn wait_returns_empty_at_once_when_nothing_names_the_directory() {
    let (_keep, dir) = unique_dir();
    let left = wait_until_unnamed(&dir, Duration::from_secs(5), Duration::from_millis(50))
        .await
        .unwrap();
    assert!(left.is_empty());
}

/// A scan that reports `script` entries in turn and counts its calls.
fn scripted(
    script: Vec<io::Result<Vec<u32>>>,
) -> (
    impl FnMut() -> io::Result<Vec<u32>>,
    std::rc::Rc<std::cell::Cell<usize>>,
) {
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = calls.clone();
    let mut script = script.into_iter();
    (
        move || {
            seen.set(seen.get() + 1);
            script.next().unwrap_or_else(|| Ok(vec![99]))
        },
        calls,
    )
}

#[tokio::test(start_paused = true)]
async fn polling_continues_until_the_scan_comes_back_clear() {
    let (scan, calls) = scripted(vec![Ok(vec![5]), Ok(vec![5]), Ok(vec![]), Ok(vec![5])]);
    let left = poll_until_clear(scan, Duration::from_secs(5), Duration::from_millis(50))
        .await
        .unwrap();
    assert!(left.is_empty());
    assert_eq!(
        calls.get(),
        3,
        "one scan up front and one per poll, stopping at the first clear one"
    );
}

#[tokio::test(start_paused = true)]
async fn polling_reports_the_last_survivors_on_expiry_and_polls_more_than_once() {
    let (scan, calls) = scripted(vec![Ok(vec![5]), Ok(vec![6]), Ok(vec![7, 8])]);
    let left = poll_until_clear(scan, Duration::from_millis(120), Duration::from_millis(50))
        .await
        .unwrap();
    // Scans at 0, 50 and 100 ms; the guard ends it before 150 ms.
    assert_eq!(calls.get(), 3);
    assert_eq!(left, [7, 8], "the last observation, not the first");
}

#[tokio::test(start_paused = true)]
async fn a_scan_error_ends_the_polling_with_that_error() {
    let (scan, _calls) = scripted(vec![
        Ok(vec![5]),
        Err(io::Error::from(io::ErrorKind::PermissionDenied)),
    ]);
    let err = poll_until_clear(scan, Duration::from_secs(5), Duration::from_millis(50))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    let (scan, _calls) = scripted(vec![Err(io::Error::from(io::ErrorKind::PermissionDenied))]);
    assert!(
        poll_until_clear(scan, Duration::from_secs(5), Duration::from_millis(50))
            .await
            .is_err()
    );
}

// ---- a process that has only just started (#991) ----

#[tokio::test(start_paused = true)]
async fn an_empty_command_line_is_read_again_until_it_is_filled_or_the_guard_ends() {
    let (guard, poll) = (Duration::from_secs(1), Duration::from_millis(100));
    for (empty, reads, found) in [(0, 1, true), (1, 2, true), (10, 11, true), (11, 11, false)] {
        let mut done = 0;
        let begin = tokio::time::Instant::now();
        let raw = read_when_started(
            || {
                done += 1;
                Ok(if done > empty {
                    b"c\0".to_vec()
                } else {
                    Vec::new()
                })
            },
            guard,
            poll,
        )
        .await
        .unwrap();
        assert_eq!((done, !raw.is_empty()), (reads, found), "{empty}");
        assert_eq!(begin.elapsed(), poll * (reads - 1), "{empty}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_process_that_goes_away_between_two_reads_is_an_error() {
    let mut answers = vec![Err(io::ErrorKind::NotFound.into()), Ok(Vec::new())];
    let read = || answers.pop().unwrap();
    let guard = Duration::from_secs(1);
    let err = read_when_started(read, guard, guard).await.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}
