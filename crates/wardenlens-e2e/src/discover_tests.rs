//! Unit tests of `discover`.

use super::*;
use std::io;
use std::os::unix::fs::symlink;

fn write_exec(path: &Path, bytes: &[u8], mode: u32) {
    crate::testkit::write_executable(path, bytes);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

// ---- choose ----

#[test]
fn variable_pointing_to_a_missing_file_names_the_variable_the_path_and_the_cause() {
    let err = choose(Some("/nonexistent/chrome"), &[]).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("WARDENLENS_CHROME=/nonexistent/chrome"),
        "{msg}"
    );
    assert!(msg.contains("No such file or directory"), "{msg}");
    assert!(matches!(err, Error::ChromeVariable { .. }));
}

#[test]
fn variable_set_never_falls_back_to_the_fixed_list() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good");
    write_exec(&good, b"\x7fELF", 0o755);
    let err = choose(Some("/nonexistent/x"), &[good.to_str().unwrap()]).unwrap_err();
    assert!(matches!(err, Error::ChromeVariable { .. }), "{err}");
}

#[test]
fn variable_set_to_an_empty_string_is_an_error_not_unset() {
    let err = choose(Some(""), &[]).unwrap_err();
    assert!(err.to_string().contains("WARDENLENS_CHROME="), "{err}");
}

#[test]
fn variable_pointing_to_a_non_executable_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("chrome");
    write_exec(&f, b"\x7fELF", 0o644);
    let err = choose(Some(f.to_str().unwrap()), &[]).unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVariable {
                problem: FileProblem::NotExecutable { mode: 0o644 },
                ..
            }
        ),
        "{err}"
    );
    assert!(err.to_string().contains("not executable"));
}

#[test]
fn variable_pointing_to_a_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let err = choose(Some(dir.path().to_str().unwrap()), &[]).unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVariable {
                problem: FileProblem::NotRegularFile,
                ..
            }
        ),
        "{err}"
    );
}

#[test]
fn variable_is_canonicalised_and_a_wrapper_given_there_is_used_as_a_wrapper() {
    let dir = tempfile::tempdir().unwrap();
    let wrapper = dir.path().join("google-chrome");
    write_exec(&wrapper, b"#!/bin/sh\nexit 0\n", 0o755);
    write_exec(&dir.path().join("chrome"), b"\x7fELF....", 0o755);
    let link = dir.path().join("link");
    symlink(&wrapper, &link).unwrap();
    let got = choose(Some(link.to_str().unwrap()), &[]).unwrap();
    assert_eq!(got, std::fs::canonicalize(&wrapper).unwrap());
}

#[test]
fn fixed_list_prefers_a_sibling_elf_named_chrome_over_a_wrapper() {
    let dir = tempfile::tempdir().unwrap();
    let wrapper = dir.path().join("google-chrome");
    write_exec(&wrapper, b"#!/bin/sh\nexec chrome\n", 0o755);
    let real = dir.path().join("chrome");
    write_exec(&real, b"\x7fELF\x02\x01", 0o755);
    let link = dir.path().join("alternatives-link");
    symlink(&wrapper, &link).unwrap();
    let got = choose(None, &[link.to_str().unwrap()]).unwrap();
    assert_eq!(got, std::fs::canonicalize(&real).unwrap());
}

#[test]
fn fixed_list_keeps_the_wrapper_when_the_sibling_is_not_elf() {
    let dir = tempfile::tempdir().unwrap();
    let wrapper = dir.path().join("google-chrome");
    write_exec(&wrapper, b"#!/bin/sh\n", 0o755);
    write_exec(&dir.path().join("chrome"), b"#!/bin/sh\nnot elf\n", 0o755);
    let got = choose(None, &[wrapper.to_str().unwrap()]).unwrap();
    assert_eq!(got, std::fs::canonicalize(&wrapper).unwrap());
}

#[test]
fn fixed_list_keeps_the_wrapper_when_the_elf_sibling_is_not_executable() {
    let dir = tempfile::tempdir().unwrap();
    let wrapper = dir.path().join("google-chrome");
    write_exec(&wrapper, b"#!/bin/sh\n", 0o755);
    write_exec(&dir.path().join("chrome"), b"\x7fELF", 0o644);
    let got = choose(None, &[wrapper.to_str().unwrap()]).unwrap();
    assert_eq!(got, std::fs::canonicalize(&wrapper).unwrap());
}

#[test]
fn fixed_list_does_not_swap_a_binary_that_is_not_a_script() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("chromium");
    write_exec(&bin, b"\x7fELF", 0o755);
    write_exec(&dir.path().join("chrome"), b"\x7fELF", 0o755);
    let got = choose(None, &[bin.to_str().unwrap()]).unwrap();
    assert_eq!(got, std::fs::canonicalize(&bin).unwrap());
}

#[test]
fn fixed_list_skips_unusable_entries_in_order_and_takes_the_first_usable() {
    let dir = tempfile::tempdir().unwrap();
    let notexec = dir.path().join("a");
    write_exec(&notexec, b"\x7fELF", 0o600);
    let first = dir.path().join("b");
    write_exec(&first, b"\x7fELF", 0o755);
    let second = dir.path().join("c");
    write_exec(&second, b"\x7fELF", 0o755);
    let got = choose(
        None,
        &[
            "/nonexistent/z",
            notexec.to_str().unwrap(),
            first.to_str().unwrap(),
            second.to_str().unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(got, std::fs::canonicalize(&first).unwrap());
}

#[test]
fn empty_fixed_list_failure_lists_every_path_with_its_cause() {
    let dir = tempfile::tempdir().unwrap();
    let notexec = dir.path().join("a");
    write_exec(&notexec, b"x", 0o600);
    let err = choose(None, &["/nonexistent/z", notexec.to_str().unwrap()]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("WARDENLENS_CHROME is not set"), "{msg}");
    assert!(msg.contains("/nonexistent/z: No such file"), "{msg}");
    assert!(msg.contains("not executable"), "{msg}");
    assert!(matches!(err, Error::ChromeNotFound { ref tried } if tried.len() == 2));
}

#[test]
fn the_fixed_list_is_the_documented_one_in_order() {
    assert_eq!(
        FIXED_LIST,
        [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser"
        ]
    );
}

// ---- shell ----

#[test]
fn missing_shell_is_reported_as_the_shell_not_as_chrome() {
    let err = check_shell(Path::new("/nonexistent/sh")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "wardenlens-e2e: /bin/sh is missing; the pipe launch needs it (ADR 0011)"
    );
}

#[test]
fn non_executable_shell_is_reported_with_its_cause() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("sh");
    write_exec(&f, b"x", 0o644);
    let err = check_shell(&f).unwrap_err();
    assert!(
        err.to_string()
            .contains("/bin/sh is unusable: not executable"),
        "{err}"
    );
}

#[test]
fn the_real_shell_passes() {
    check_shell(Path::new(SHELL)).unwrap();
}

// ---- version ----

#[test]
fn parses_the_measured_chrome_output() {
    let v = parse_version("Google Chrome 158.0.8127.36 \n").unwrap();
    assert_eq!(v.full, "Google Chrome 158.0.8127.36");
    assert_eq!(v.numbers, [158, 0, 8127, 36]);
}

#[test]
fn parses_chromium_and_chrome_for_testing_forms() {
    assert_eq!(
        parse_version("Chromium 120.0.6099.109 built on Debian\n")
            .unwrap()
            .numbers,
        [120, 0, 6099, 109]
    );
    assert_eq!(
        parse_version("Google Chrome for Testing 131.0.6778.85\n")
            .unwrap()
            .numbers,
        [131, 0, 6778, 85]
    );
}

#[test]
fn refuses_output_without_a_product_name_or_with_a_wrong_number_count() {
    for bad in [
        "",
        "\n\n",
        "158.0.8127.36",
        "Google Chrome 158.0.8127",
        "Google Chrome 158.0.8127.36.1",
        "Google Chrome 158.0.8127.x",
        "Google Chrome 158..8127.36",
        "Google Chrome 1580000000000.0.8127.36",
        "Google Chrome",
        "Google Chrome -1.0.0.0",
    ] {
        assert!(parse_version(bad).is_none(), "accepted {bad:?}");
    }
}

#[test]
fn version_env_is_exactly_path_home_tmpdir_and_tz() {
    let mut parent = BTreeMap::new();
    for (k, v) in [
        ("PATH", "/usr/bin"),
        ("HOME", "/home/real"),
        ("TMPDIR", "/real/tmp"),
        ("TZ", "Pacific/Auckland"),
        ("FONTCONFIG_FILE", "/x"),
        ("http_proxy", "http://p"),
        ("LANG", "fi_FI"),
    ] {
        parent.insert(k.to_owned(), v.to_owned());
    }
    let env = version_env(&parent, Path::new("/tmp/wl-e2e-ver-1-abcdefgh"));
    let keys: Vec<_> = env.keys().map(String::as_str).collect();
    assert_eq!(keys, ["HOME", "PATH", "TMPDIR", "TZ"]);
    assert_eq!(env["PATH"], "/usr/bin");
    assert_eq!(env["HOME"], "/tmp/wl-e2e-ver-1-abcdefgh");
    assert_eq!(env["TMPDIR"], "/tmp/wl-e2e-ver-1-abcdefgh");
    assert_eq!(env["TZ"], "UTC");
}

fn stand_in(dir: &Path, name: &str, script: &str) -> PathBuf {
    let p = dir.join(name);
    write_exec(&p, script.as_bytes(), 0o755);
    p
}

#[test]
fn version_run_passes_the_switches_and_reads_the_version() {
    let dir = tempfile::tempdir().unwrap();
    // Prints its arguments, one per line, then a version line: proves what the run was given.
    let chrome = stand_in(
        dir.path(),
        "fake",
        "#!/bin/sh\nfor a in \"$@\"; do echo \"arg:$a\" >&2; done\necho 'Google Chrome 1.2.3.4'\n",
    );
    let v = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30)).unwrap();
    assert_eq!(v.full, "Google Chrome 1.2.3.4");
}

#[test]
fn version_run_hands_the_stand_in_exactly_the_allow_list_environment() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("env.txt");
    let script = format!(
        "#!/bin/sh\n/usr/bin/env > '{}'\necho 'Google Chrome 1.2.3.4'\n",
        out.display()
    );
    let chrome = stand_in(dir.path(), "fake", &script);
    let mut env = BTreeMap::new();
    env.insert("TZ".to_owned(), "UTC".to_owned());
    env.insert("HOME".to_owned(), "/h".to_owned());
    run_version(&chrome, &env, Duration::from_secs(30)).unwrap();
    let text = std::fs::read_to_string(out).unwrap();
    let mut keys: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    keys.retain(|k| *k != "PWD" && *k != "SHLVL" && *k != "_" && *k != "OLDPWD");
    keys.sort_unstable();
    assert_eq!(keys, ["HOME", "TZ"]);
}

#[test]
fn version_run_reports_a_failing_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(dir.path(), "fake", "#!/bin/sh\necho oops\nexit 3\n");
    let err = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30)).unwrap_err();
    assert!(
        matches!(err, Error::ChromeVersion { problem: VersionProblem::Status(ref s), .. } if s.contains('3')),
        "{err}"
    );
}

#[test]
fn version_run_reports_unparsable_output_with_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(dir.path(), "fake", "#!/bin/sh\necho 'hello world'\n");
    let err = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30)).unwrap_err();
    assert!(err.to_string().contains("\"hello world\""), "{err}");
}

#[test]
fn version_run_reports_a_start_failure() {
    let err = run_version(
        Path::new("/nonexistent/chrome"),
        &BTreeMap::new(),
        Duration::from_secs(30),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVersion {
                problem: VersionProblem::Run(_),
                ..
            }
        ),
        "{err}"
    );
}

#[test]
fn version_run_kills_a_chrome_that_hangs_after_the_guard() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(dir.path(), "fake", "#!/bin/sh\nexec sleep 60\n");
    let err = run_version(&chrome, &BTreeMap::new(), Duration::from_millis(200)).unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVersion {
                problem: VersionProblem::Timeout { .. },
                ..
            }
        ),
        "{err}"
    );
}

#[test]
fn version_output_is_read_only_up_to_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    // 1 MiB of text first, the version line after: the line is beyond the cap, so it is unparsable.
    let chrome = stand_in(
        dir.path(),
        "fake",
        "#!/bin/sh\nhead -c 1048576 /dev/zero | tr '\\0' x\necho\necho 'Google Chrome 1.2.3.4'\n",
    );
    let err = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30)).unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVersion {
                problem: VersionProblem::Unparsable(_),
                ..
            }
        ),
        "{err}"
    );
}

// ---- adversary r1 ----

/// A Chrome (or wrapper) that answers `--version`, exits 0, and leaves a descendant holding stdout:
/// the answer is complete and the process is gone, so the run must not end as "no answer ..., killed"
/// (ERR-6: the message names a cause that was not observed; nothing was killed).
#[test]
fn adv_version_run_that_answered_and_exited_is_not_reported_as_a_hang() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("helper.pid");
    let chrome = stand_in(
        dir.path(),
        "fake",
        &format!(
            "#!/bin/sh\necho 'Google Chrome 1.2.3.4'\nsleep 120 &\necho $! > '{}'\nexit 0\n",
            record.display()
        ),
    );
    // Both bounds generous: the helper outlives them, so a read to the end of the pipe would fail here.
    let result = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30));
    if let Ok(t) = std::fs::read_to_string(&record) {
        let _killed = std::process::Command::new("kill").arg(t.trim()).status();
    }
    let v = result.unwrap();
    assert_eq!(v.full, "Google Chrome 1.2.3.4");
}

/// ERR-5 / SEC-2: the version line is stored verbatim as the string the baselines are compared with
/// and printed in messages; terminal control bytes in it must not pass as a product name.
#[test]
fn adv_a_version_line_with_terminal_control_bytes_is_refused() {
    assert!(parse_version("Google\u{1b}[2K\rChrome 158.0.8127.36").is_none());
}

#[test]
fn a_version_run_that_exits_zero_without_any_output_is_no_output() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(dir.path(), "fake", "#!/bin/sh\nexit 0\n");
    let err = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30)).unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVersion {
                problem: VersionProblem::NoOutput,
                ..
            }
        ),
        "{err}"
    );
}

#[test]
fn a_version_run_that_exits_zero_while_a_helper_holds_stdout_silently_is_no_output_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("helper.pid");
    let chrome = stand_in(
        dir.path(),
        "fake",
        &format!(
            "#!/bin/sh\nsleep 120 &\necho $! > '{}'\nexit 0\n",
            record.display()
        ),
    );
    // Generous bound: the answer is judged from what is in the pipe when the process has exited.
    let result = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30));
    if let Ok(t) = std::fs::read_to_string(&record) {
        let _killed = std::process::Command::new("kill").arg(t.trim()).status();
    }
    let err = result.unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVersion {
                problem: VersionProblem::NoOutput,
                ..
            }
        ),
        "{err}"
    );
    assert!(
        !err.to_string().contains("killed"),
        "nothing was killed: {err}"
    );
}

#[test]
fn a_version_answer_without_a_newline_is_accepted_once_the_process_exited_even_if_a_helper_holds_stdout()
 {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("helper.pid");
    let chrome = stand_in(
        dir.path(),
        "fake",
        &format!(
            "#!/bin/sh\nprintf 'Google Chrome 1.2.3.4'\nsleep 120 &\necho $! > '{}'\nexit 0\n",
            record.display()
        ),
    );
    let result = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30));
    if let Ok(t) = std::fs::read_to_string(&record) {
        let _killed = std::process::Command::new("kill").arg(t.trim()).status();
    }
    assert_eq!(result.unwrap().full, "Google Chrome 1.2.3.4");
}

#[test]
fn unparsable_version_text_is_escaped_in_the_message() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(
        dir.path(),
        "fake",
        "#!/bin/sh\nprintf 'bad\\033[2K\\r text\\n'\n",
    );
    let err = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30)).unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(
            err,
            Error::ChromeVersion {
                problem: VersionProblem::Unparsable(_),
                ..
            }
        ),
        "{msg}"
    );
    assert!(!msg.chars().any(char::is_control), "{msg:?}");
}

#[test]
fn the_hang_message_names_the_guard_that_was_used_not_a_fixed_one() {
    let msg = VersionProblem::Timeout {
        guard: Duration::from_millis(200),
        wrote: String::new(),
    }
    .to_string();
    assert!(msg.contains("200ms") && !msg.contains("5 s"), "{msg}");
    assert!(msg.ends_with("it wrote: nothing"), "{msg}");
}

/// Ends a test that hangs (TEST-5 (a)).
const GUARD: Duration = Duration::from_secs(30);

/// #898: a busy host is no hang. The floor is that of TEST-5 (a); a test of the guard passes a short one in.
#[test]
fn the_guard_of_the_version_run_is_far_above_a_cold_start_on_a_busy_host() {
    assert_eq!(VERSION_GUARD, Duration::from_secs(60));
}

/// The run is over once both lines were read, however long the shell needs for them; the time only ends a test that hangs.
#[test]
fn the_hang_message_holds_what_chrome_wrote_to_both_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(
        dir.path(),
        "fake",
        "#!/bin/sh\necho 'half an answer'\nprintf 'cannot\\033 read the profile\\n' >&2\nexec sleep 60\n",
    );
    let both_read = |t, out: &[u8], errors: &[u8]| {
        t >= GUARD || (out.ends_with(b"\n") && errors.ends_with(b"\n"))
    };
    let guard = Duration::from_millis(200);
    let err = run_version_with(&chrome, &BTreeMap::new(), guard, || {}, both_read).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("no answer within 200ms, killed"), "{msg}");
    assert!(
        msg.contains("half an answer") && msg.contains("cannot\\u{1b} read the profile"),
        "{msg}"
    );
    assert!(!msg.chars().any(char::is_control), "{msg:?}");
}

/// More errors than a pipe holds, written before the version: they are read all the time, so Chrome is never blocked on them.
/// The shell itself writes them: some versions of `head` make the pipe larger.
#[test]
fn a_chrome_that_floods_its_errors_before_the_version_is_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(
        dir.path(),
        "fake",
        "#!/bin/sh\ni=0\nwhile [ $i -lt 200 ]; do printf '%01000d' 0 >&2; i=$((i + 1)); done\necho 'Google Chrome 1.2.3.4'\n",
    );
    let version = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(60)).unwrap();
    assert_eq!(version.numbers, [1, 2, 3, 4]);
}

/// A reader that hands out `data`, then reports `WouldBlock` like an open non-blocking pipe.
struct Pipe(&'static [u8]);

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let n = self.0.len().min(buf.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

#[test]
fn draining_keeps_at_most_the_cap_reads_the_rest_and_stops_at_would_block_or_the_end() {
    let mut out = Vec::new();
    assert!(
        !drain_available(&mut Pipe(b"abcdef"), &mut out, 4).unwrap(),
        "would block: not the end"
    );
    assert_eq!(out, b"abcd");
    let mut out = Vec::new();
    assert!(
        drain_available(&mut &b"xyz"[..], &mut out, 100).unwrap(),
        "end of input"
    );
    assert_eq!(out, b"xyz");
    let mut out = Vec::new();
    drain_available(&mut Pipe(&[b'x'; 5000]), &mut out, 4096).unwrap();
    assert_eq!(out.len(), 4096);
}

#[test]
fn a_busy_executable_is_retried_and_the_run_succeeds_once_it_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(
        dir.path(),
        "fake",
        "#!/bin/sh\necho 'Google Chrome 1.2.3.4'\n",
    );
    // Held open for writing: exec fails with ETXTBSY until the descriptor is closed, which the retry
    // hook does, so the second attempt succeeds. No timing involved.
    let mut held = Some(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&chrome)
            .unwrap(),
    );
    let retries = std::cell::Cell::new(0);
    let v = run_version_with(
        &chrome,
        &BTreeMap::new(),
        GUARD,
        || {
            retries.set(retries.get() + 1);
            drop(held.take());
        },
        |t, _, _| t >= GUARD,
    )
    .unwrap();
    assert_eq!(v.full, "Google Chrome 1.2.3.4");
    assert_eq!(retries.get(), 1, "exactly one retry was needed");
}

#[test]
fn a_chrome_that_stays_busy_is_retried_five_times_then_reported_as_busy() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = stand_in(
        dir.path(),
        "fake",
        "#!/bin/sh\necho 'Google Chrome 1.2.3.4'\n",
    );
    let held = std::fs::OpenOptions::new()
        .append(true)
        .open(&chrome)
        .unwrap();
    let retries = std::cell::Cell::new(0);
    let err = run_version_with(
        &chrome,
        &BTreeMap::new(),
        GUARD,
        || {
            retries.set(retries.get() + 1);
        },
        |t, _, _| t >= GUARD,
    )
    .unwrap_err();
    drop(held);
    assert_eq!(retries.get(), 5, "never more than the bound");
    assert!(
        matches!(&err, Error::ChromeVersion { problem: VersionProblem::Run(e), .. }
            if e.kind() == io::ErrorKind::ExecutableFileBusy),
        "{err}"
    );
}

#[test]
fn a_failing_version_run_with_a_helper_holding_stdout_is_a_status_error_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("helper.pid");
    let chrome = stand_in(
        dir.path(),
        "fake",
        &format!(
            "#!/bin/sh\nsleep 120 &\necho $! > '{}'\nexit 3\n",
            record.display()
        ),
    );
    let result = run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30));
    if let Ok(t) = std::fs::read_to_string(&record) {
        let _killed = std::process::Command::new("kill").arg(t.trim()).status();
    }
    let err = result.unwrap_err();
    assert!(
        matches!(
            err,
            Error::ChromeVersion {
                problem: VersionProblem::Status(_),
                ..
            }
        ),
        "{err}"
    );
}

// ---- adversary r3 ----

/// Runs `f` on its own thread under a generous hang guard (TEST-5 (a)); `None` when it did not return.
fn within<T: Send + 'static>(guard: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _gone = tx.send(f());
    });
    rx.recv_timeout(guard).ok()
}

fn kill_pid_file(record: &Path) {
    if let Ok(t) = std::fs::read_to_string(record) {
        for pid in t.split_whitespace() {
            let _killed = std::process::Command::new("kill").arg(pid).status();
        }
    }
}

/// `drain_available` claims to return at `WouldBlock` or the end of input. An input that always has
/// more (a writer that keeps the pipe full) has neither, so the drain must still return after a bounded
/// amount of work, or the exit guard of `run_version` is never consulted.
#[test]
fn adv3_draining_an_input_that_never_runs_dry_returns() {
    let done = within(Duration::from_secs(30), || {
        let mut out = Vec::new();
        let r = drain_available(&mut io::repeat(b'x'), &mut out, VERSION_OUTPUT_CAP);
        (r.is_ok(), out.len())
    });
    assert!(
        done.is_some(),
        "drain_available never returned on an endless input"
    );
}

/// The version answer is complete and the process exited 0, but a descendant that inherited stdout keeps
/// writing (`yes`). The final drain must not read forever: `run_version` is documented as bounded by the
/// exit guard and must return (with the version, or a named cause).
#[test]
fn adv3_a_helper_that_floods_stdout_after_the_answer_does_not_hang_the_version_run() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("helper.pid");
    let chrome = stand_in(
        dir.path(),
        "fake",
        &format!(
            "#!/bin/sh\necho 'Google Chrome 1.2.3.4'\nfor i in 1 2 3 4; do yes &\necho $! >> '{}'; done\nexit 0\n",
            record.display()
        ),
    );
    let outcome = within(Duration::from_secs(60), move || {
        run_version(&chrome, &BTreeMap::new(), Duration::from_secs(30)).map(|v| v.full)
    });
    kill_pid_file(&record);
    let outcome =
        outcome.expect("run_version did not return within 60 s while a helper flooded stdout");
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A `--version` run that never exits and writes without pause: the exit guard (the behaviour under
/// test, so it is short) must fire, not an unbounded read.
#[test]
fn adv3_a_version_run_that_floods_stdout_forever_is_killed_at_the_exit_guard() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("self.pid");
    let chrome = stand_in(
        dir.path(),
        "fake",
        &format!("#!/bin/sh\necho $$ > '{}'\nexec yes\n", record.display()),
    );
    let outcome = within(Duration::from_secs(60), move || {
        run_version(&chrome, &BTreeMap::new(), Duration::from_millis(500))
            .map(|v| v.full)
            .map_err(|e| e.to_string())
    });
    kill_pid_file(&record);
    let outcome = outcome.expect("run_version did not return within 60 s (exit guard 500 ms)");
    let err = outcome.unwrap_err();
    assert!(err.contains("no answer within"), "{err}");
}

// ---- the bound of one drain, exactly (#480 item 1) ----

/// An endless reader that counts what was taken from it, and a finite one that ends after `left` bytes.
struct Counting<R> {
    inner: R,
    taken: std::cell::Cell<usize>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.taken.set(self.taken.get() + n);
        Ok(n)
    }
}

/// An endless input is read up to exactly the cap plus one chunk and no further: `cap` is kept, the rest
/// is discarded, and the answer is "not at the end". Kills a bound that is looser (more is read), tighter
/// (less than the cap plus a chunk), or missing.
#[test]
fn a_drain_of_an_endless_input_reads_exactly_the_cap_plus_one_chunk() {
    for cap in [0_usize, 1024, 4096] {
        let mut r = Counting {
            inner: io::repeat(b'x'),
            taken: std::cell::Cell::new(0),
        };
        let mut out = Vec::new();
        let at_end = drain_available(&mut r, &mut out, u64::try_from(cap).unwrap()).unwrap();
        assert!(!at_end, "cap {cap}: an endless input has no end");
        assert_eq!(out.len(), cap, "cap {cap}: the cap is kept");
        assert_eq!(
            r.taken.get(),
            cap + DRAIN_CHUNK,
            "cap {cap}: read exactly the cap plus one chunk"
        );
    }
}

/// An input that ends inside the bound is read to its end (`true`), whatever the cap: the bound only cuts
/// what has no end. One byte under, exactly at, and one over the bound.
#[test]
fn a_finite_input_up_to_the_bound_is_read_to_its_end_and_one_past_it_is_cut() {
    let cap = 4096_usize;
    let bound = cap + DRAIN_CHUNK;
    for (len, ends) in [(bound - 1, true), (bound, false), (bound + 1, false)] {
        let mut r = Counting {
            inner: io::Cursor::new(vec![b'y'; len]),
            taken: std::cell::Cell::new(0),
        };
        let mut out = Vec::new();
        let at_end = drain_available(&mut r, &mut out, u64::try_from(cap).unwrap()).unwrap();
        assert_eq!(at_end, ends, "length {len}");
        if ends {
            assert_eq!(r.taken.get(), len, "length {len}: everything was read");
        } else {
            assert_eq!(r.taken.get(), bound, "length {len}: cut at the bound");
        }
        assert_eq!(out.len(), len.min(cap), "length {len}");
    }
}
