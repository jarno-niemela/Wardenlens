//! Adversary round 1 (#285): attacks on the public launch path with harmless stand-ins for Chrome.
//!
//! No real Chrome is started. Every stand-in is a `/bin/sh` script in a private temp dir; a script's
//! `/proc/<pid>/cmdline` starts with the script path, so a stand-in that got as far as the runtime check
//! would be refused there. Each stand-in either fails the version run or exits before the first protocol
//! answer, so no test here reaches the network or a browser.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::print_stdout,
    clippy::assert_is_empty,
    reason = "integration-test helpers outside #[test] fns (clippy.toml in-tests allowances do not reach them); the child-mode test reports its result on stdout; emptiness is asserted directly"
)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use wardenlens_e2e::error::Error;
use wardenlens_e2e::{Browser, BrowserPermit};

/// Answers the `--version` run like Chrome; everything after it is the "browser" body.
const VERSION: &str = r#"for a in "$@"; do [ "$a" = "--version" ] && { echo 'Google Chrome 1.2.3.4'; exit 0; }; done"#;

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn leftovers(base: &Path) -> Vec<String> {
    std::fs::read_dir(base)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("wl-e2e-"))
        .collect()
}

/// A hang guard only (TEST-5 (a)).
async fn guarded<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f)
        .await
        .unwrap()
}

/// Launches `chrome` with `TMPDIR=base` and returns the error (every stand-in here must fail).
async fn launch_err(base: &str, chrome: &Path) -> Error {
    let e = env(&[
        ("WARDENLENS_CHROME", chrome.to_str().unwrap()),
        ("PATH", "/usr/bin:/bin"),
        ("TMPDIR", base),
    ]);
    match guarded(Browser::launch_with_env_settled(
        BrowserPermit::acquire().await.unwrap(),
        e,
    ))
    .await
    {
        Ok(b) => {
            b.teardown().await.unwrap();
            panic!("a stand-in passed the launch");
        }
        Err(e) => e,
    }
}

// ---- discovery through the public entry point ----

#[tokio::test]
async fn adv_variable_naming_a_dangling_symlink_a_directory_or_a_fifo_is_an_error_naming_the_variable()
 {
    let tmp = tempfile::tempdir().unwrap();
    let dangling = tmp.path().join("dangling");
    std::os::unix::fs::symlink(tmp.path().join("nowhere"), &dangling).unwrap();
    let dir = tmp.path().join("adir");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let fifo = tmp.path().join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let loop_a = tmp.path().join("loop_a");
    std::os::unix::fs::symlink(tmp.path().join("loop_b"), &loop_a).unwrap();
    std::os::unix::fs::symlink(&loop_a, tmp.path().join("loop_b")).unwrap();
    let with_newline = format!("{}\n", script(tmp.path(), "nl", VERSION).display());
    for value in [
        dangling.to_str().unwrap(),
        dir.to_str().unwrap(),
        fifo.to_str().unwrap(),
        loop_a.to_str().unwrap(),
        with_newline.as_str(),
        "relative/does/not/exist",
    ] {
        let e = env(&[
            ("WARDENLENS_CHROME", value),
            ("PATH", "/usr/bin:/bin"),
            ("TMPDIR", tmp.path().to_str().unwrap()),
        ]);
        let err = guarded(Browser::launch_with_env_settled(
            BrowserPermit::acquire().await.unwrap(),
            e,
        ))
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            matches!(err, Error::ChromeVariable { .. }),
            "{value:?}: {msg}"
        );
        assert!(msg.contains("WARDENLENS_CHROME="), "{value:?}: {msg}");
        assert!(leftovers(tmp.path()).is_empty(), "{value:?}");
    }
}

/// Child mode of the test below: runs only when the parent sets `ADV_R1_CHILD`, then calls the
/// process-environment entry point and prints the error.
#[tokio::test]
async fn adv_child_launch_with_the_process_environment() {
    if std::env::var_os("ADV_R1_CHILD").is_none() {
        return;
    }
    match guarded(Browser::launch(BrowserPermit::acquire().await.unwrap())).await {
        Ok(b) => {
            b.teardown().await.unwrap();
            println!("ADV-RESULT: launched");
        }
        Err(e) => println!("ADV-RESULT: {e}"),
    }
}

/// ADR 0011 section 2: "If `WARDENLENS_CHROME` is set, it alone is used ... a wrong value is an error,
/// never a silent fallback". A value that is not UTF-8 is set, so it must be an error naming the
/// variable. `TMPDIR` points at a missing directory so that a fallback to the fixed list fails at the
/// layout step and never starts the host's Chrome.
#[test]
fn adv_a_non_utf8_chrome_variable_is_an_error_naming_it_not_a_fallback_to_the_fixed_list() {
    use std::os::unix::ffi::OsStrExt;
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "adv_child_launch_with_the_process_environment",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("ADV_R1_CHILD", "1")
        .env("TMPDIR", "/nonexistent-wl-adv-r1")
        .env(
            "WARDENLENS_CHROME",
            std::ffi::OsStr::from_bytes(b"/nonexistent/chr\xffome"),
        )
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    // libtest prints the test name on the same line before the captured output.
    let line = stdout
        .lines()
        .find_map(|l| l.split_once("ADV-RESULT: ").map(|(_, r)| r))
        .unwrap_or_else(|| panic!("the child printed no result: {stdout}"));
    assert!(
        line.contains("WARDENLENS_CHROME") && !line.contains("is not set"),
        "a set, non-UTF-8 WARDENLENS_CHROME was ignored: {line}"
    );
}

// ---- the base directory and the socket-length cap, observed by the stand-in ----

/// Records `$TMPDIR`, `$HOME` and `harness.pid` as the browser sees them, then exits before answering.
fn recorder(dir: &Path, record: &Path) -> PathBuf {
    script(
        dir,
        "chrome",
        &format!(
            "{VERSION}\nprintf '%s\\n%s\\n' \"$TMPDIR\" \"$HOME\" > '{}'\ncat \"$TMPDIR/../harness.pid\" >> '{}'\nexit 3",
            record.display(),
            record.display()
        ),
    )
}

fn recorded(record: &Path) -> Vec<String> {
    std::fs::read_to_string(record)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The longest `TMPDIR` the socket arithmetic allows (ADR 0011 section 2: `len(TMPDIR) <= 62`).
const MAX_TMPDIR: usize = 62;

#[tokio::test]
async fn adv_a_base_of_exactly_34_bytes_is_used_and_35_falls_back_to_tmp() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let record = stand.path().join("record");
    let chrome = recorder(stand.path(), &record);
    let prefix = format!("{}/", tmp.path().display());
    for (len, multibyte) in [(34, false), (34, true), (35, false), (35, true)] {
        let mut name = String::new();
        if multibyte {
            name.push('é'); // two bytes
        }
        while prefix.len() + name.len() < len {
            name.push('x');
        }
        let base = format!("{prefix}{name}");
        assert_eq!(base.len(), len);
        std::fs::create_dir(&base).unwrap();
        let err = launch_err(&base, &chrome).await;
        assert!(err.to_string().contains("exit status: 3"), "{err}");
        let r = recorded(&record);
        let want_base = if len <= 34 { base.as_str() } else { "/tmp" };
        assert!(
            r[0].starts_with(&format!("{want_base}/wl-e2e-")) && r[0].ends_with("/tmp"),
            "len {len}: TMPDIR {}",
            r[0]
        );
        assert!(r[0].len() <= MAX_TMPDIR, "len {len}: {}", r[0]);
        assert!(leftovers(Path::new(&base)).is_empty(), "len {len}");
    }
}

#[tokio::test]
async fn adv_the_browser_sees_its_own_layout_and_a_harness_pid_of_this_process() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let record = stand.path().join("record");
    let chrome = recorder(stand.path(), &record);
    let err = launch_err(tmp.path().to_str().unwrap(), &chrome).await;
    assert!(err.to_string().contains("exit status: 3"), "{err}");
    let r = recorded(&record);
    let dir = r[0].strip_suffix("/tmp").unwrap();
    assert_eq!(r[1], format!("{dir}/profile"));
    let mut fields = r[2].split(' ');
    assert_eq!(
        fields.next().unwrap(),
        std::process::id().to_string(),
        "{}",
        r[2]
    );
    assert!(fields.next().unwrap().parse::<u64>().is_ok(), "{}", r[2]);
    assert!(leftovers(tmp.path()).is_empty());
}

/// An empty or relative `TMPDIR` is resolved against the working directory (tempfile makes it
/// absolute), so the base is no longer "at most 34 bytes": under `cargo test` it is the crate
/// directory, and `<dir>/tmp` exceeds the 62 bytes the `SingletonSocket` path needs.
#[tokio::test]
async fn adv_an_empty_or_relative_tmpdir_never_lifts_the_socket_length_cap() {
    let stand = tempfile::tempdir().unwrap();
    let record = stand.path().join("record");
    let chrome = recorder(stand.path(), &record);
    for base in ["", "."] {
        let err = launch_err(base, &chrome).await;
        assert!(
            err.to_string().contains("exit status: 3"),
            "{base:?}: {err}"
        );
        let r = recorded(&record);
        assert!(
            Path::new(&r[0]).is_absolute() && r[0].len() <= MAX_TMPDIR,
            "TMPDIR={base:?} gave the browser TMPDIR {} ({} bytes, cap {MAX_TMPDIR})",
            r[0],
            r[0].len()
        );
    }
}

// ---- the environment the browser really gets ----

#[tokio::test]
async fn adv_the_running_browser_gets_only_the_allow_list_whatever_the_parent_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let record = stand.path().join("env");
    let chrome = script(
        stand.path(),
        "chrome",
        &format!("{VERSION}\nenv > '{}'\nexit 3", record.display()),
    );
    let mut e = env(&[
        ("WARDENLENS_CHROME", chrome.to_str().unwrap()),
        ("PATH", "/usr/bin:/bin"),
        ("TMPDIR", tmp.path().to_str().unwrap()),
        ("TZ", "Pacific/Auckland"),
        ("LANG", "fi_FI.UTF-8"),
        ("LC_ALL", "fi_FI.UTF-8"),
        ("http_proxy", "http://198.51.100.1:3128"),
        ("HTTPS_PROXY", "http://198.51.100.1:3128"),
        ("DISPLAY", ":0"),
        ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ("LD_PRELOAD", "/nonexistent/evil.so"),
        ("CHROME_WRAPPER", "x"),
    ]);
    e.insert("BASH_ENV".to_owned(), "/nonexistent/bashenv".to_owned());
    let err = guarded(Browser::launch_with_env_settled(
        BrowserPermit::acquire().await.unwrap(),
        e,
    ))
    .await
    .unwrap_err();
    assert!(err.to_string().contains("exit status: 3"), "{err}");
    let text = std::fs::read_to_string(&record).unwrap();
    let mut keys: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, _)| k)
        .collect();
    // `/bin/sh` itself adds PWD (and, for some shells, SHLVL and `_`); nothing else may appear.
    keys.retain(|k| !matches!(*k, "PWD" | "SHLVL" | "_" | "OLDPWD"));
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["FONTCONFIG_FILE", "HOME", "PATH", "TMPDIR", "TZ"],
        "{text}"
    );
    assert!(text.lines().any(|l| l == "TZ=UTC"), "{text}");
    assert!(leftovers(tmp.path()).is_empty());
}

// ---- early exit and hostile stderr ----

#[tokio::test]
async fn adv_a_browser_killed_by_a_signal_before_answering_names_the_signal_and_the_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let chrome = script(
        stand.path(),
        "chrome",
        &format!("{VERSION}\necho 'last words' >&2\nkill -9 $$"),
    );
    let err = launch_err(tmp.path().to_str().unwrap(), &chrome).await;
    let msg = err.to_string();
    assert!(matches!(err, Error::Closed(_)), "{msg}");
    assert!(msg.contains("signal: 9"), "{msg}");
    assert!(msg.contains("last words"), "{msg}");
    assert!(leftovers(tmp.path()).is_empty());
}

#[tokio::test]
async fn adv_a_hostile_stderr_flood_is_bounded_in_the_early_exit_message() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    // 8 MiB without a newline, 500 short lines, invalid UTF-8 and NUL bytes, then the final line.
    let chrome = script(
        stand.path(),
        "chrome",
        &format!(
            "{VERSION}\nhead -c 8388608 /dev/zero | tr '\\0' A >&2\necho >&2\n\
             i=0; while [ $i -lt 500 ]; do echo \"line $i\" >&2; i=$((i+1)); done\n\
             printf 'bad \\377\\376 nul \\000 end\\n' >&2\necho 'the very last line' >&2\nexit 7"
        ),
    );
    let err = launch_err(tmp.path().to_str().unwrap(), &chrome).await;
    let msg = err.to_string();
    assert!(
        msg.contains("exit status: 7"),
        "{}",
        &msg[..msg.len().min(500)]
    );
    assert!(
        msg.contains("the very last line"),
        "the tail ends with the last line"
    );
    assert!(
        !msg.contains("line 449\n"),
        "only the last 50 lines are kept"
    );
    assert!(msg.contains("line 499"));
    assert!(msg.len() < 50 * 4097 + 4096, "{} bytes", msg.len());
    assert!(leftovers(tmp.path()).is_empty());
}

/// ERR-5 / SEC-2: Chrome's stderr is untrusted; the failure message must not carry raw terminal control
/// sequences (an escape can rewrite or hide the developer's terminal output, a carriage return can
/// overwrite the visible line).
#[tokio::test]
async fn adv_terminal_control_bytes_in_stderr_do_not_reach_the_message_raw() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let chrome = script(
        stand.path(),
        "chrome",
        &format!(
            "{VERSION}\nprintf 'real error\\r\\033[2K\\033]0;pwned\\007all good\\n' >&2\nexit 3"
        ),
    );
    let err = launch_err(tmp.path().to_str().unwrap(), &chrome).await;
    let msg = err.to_string();
    assert!(msg.contains("exit status: 3"), "{msg:?}");
    assert!(
        !msg.contains('\u{1b}') && !msg.contains('\r') && !msg.contains('\u{7}'),
        "raw control bytes from Chrome's stderr in the message: {msg:?}"
    );
}
