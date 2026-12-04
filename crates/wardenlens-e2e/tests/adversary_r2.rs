//! Adversary round 2 (#285): attacks on the public launch path with harmless stand-ins for Chrome.
//!
//! No real Chrome is started. Every stand-in is a `/bin/sh` script in a private temp dir; each one either
//! fails the version run or exits before the first protocol answer, so no test here reaches the network
//! or a browser. Every helper process a stand-in starts records its pid and is killed by the test.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::assert_is_empty,
    reason = "integration-test helpers outside #[test] fns (clippy.toml in-tests allowances do not reach them); emptiness is asserted directly"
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

async fn launch_err(base: &Path, chrome: &Path) -> Error {
    let e = env(&[
        ("WARDENLENS_CHROME", chrome.to_str().unwrap()),
        ("PATH", "/usr/bin:/bin"),
        ("TMPDIR", base.to_str().unwrap()),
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

fn kill_recorded(record: &Path) {
    if let Ok(t) = std::fs::read_to_string(record) {
        for pid in t.split_whitespace() {
            let _killed = std::process::Command::new("kill").arg(pid).status();
        }
    }
}

/// Brief r2: "The version run that answered and exited, while a background child holds stdout, must be
/// Ok with the version (stop reading at the first complete line, or once the child exits) or name what
/// was observed." Here the answer has no trailing newline. The process exited 0 and printed a valid
/// version, so the run must either accept it (the browser body then exits 3) or name the text it saw;
/// "exited but printed no version line" names a cause that was not observed (ERR-6), after waiting
/// the whole 5 s guard.
#[tokio::test]
async fn adv2_a_version_answer_without_a_newline_while_a_helper_holds_stdout_is_not_no_output() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let record = stand.path().join("helper.pid");
    let chrome = script(
        stand.path(),
        "chrome",
        &format!(
            r#"for a in "$@"; do [ "$a" = "--version" ] && {{ printf 'Google Chrome 1.2.3.4'; sleep 60 & echo $! > '{}'; exit 0; }}; done
exit 3"#,
            record.display()
        ),
    );
    let err = launch_err(tmp.path(), &chrome).await;
    kill_recorded(&record);
    let msg = err.to_string();
    assert!(
        msg.contains("exit status: 3") || msg.contains("Google Chrome 1.2.3.4"),
        "the version answer was printed and the process exited 0: {msg}"
    );
    assert!(leftovers(tmp.path()).is_empty());
}

/// The `ETXTBSY` retry is bounded (`BUSY_RETRIES`, "a few times, never more"): a Chrome path that stays open for writing
/// (a binary being replaced) must end as a version-run error naming the cause, not a loop, and leave
/// nothing behind.
#[tokio::test]
async fn adv2_a_chrome_that_stays_busy_for_writing_ends_as_a_named_version_error() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let chrome = script(stand.path(), "chrome", &format!("{VERSION}\nexit 3"));
    let held = std::fs::OpenOptions::new()
        .append(true)
        .open(&chrome)
        .unwrap();
    let err = launch_err(tmp.path(), &chrome).await;
    drop(held);
    let msg = err.to_string();
    assert!(
        matches!(err, Error::ChromeVersion { .. }) && msg.to_lowercase().contains("busy"),
        "{msg}"
    );
    assert!(msg.contains(chrome.to_str().unwrap()), "{msg}");
    assert!(leftovers(tmp.path()).is_empty());
}

/// Leak check over the public failure paths: after an early exit, a version failure and a killed
/// browser, no process names any directory under the base, and the base holds no harness directory.
#[tokio::test]
async fn adv2_failed_launches_leave_no_process_naming_the_base_and_no_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let stand = tempfile::tempdir().unwrap();
    let bodies = [
        format!("{VERSION}\nexit 3"),
        "exit 4".to_owned(),
        format!("{VERSION}\nkill -9 $$"),
        format!("{VERSION}\necho x >&2\nexit 0"),
    ];
    for (i, body) in bodies.iter().enumerate() {
        let chrome = script(stand.path(), &format!("chrome{i}"), body);
        let _err = launch_err(tmp.path(), &chrome).await;
        assert!(leftovers(tmp.path()).is_empty(), "{body}");
    }
    let needle = tmp.path().to_str().unwrap().as_bytes().to_vec();
    let mut naming = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if let Ok(raw) = std::fs::read(entry.path().join("cmdline"))
            && raw.windows(needle.len()).any(|w| w == needle.as_slice())
        {
            naming.push(pid);
        }
    }
    assert!(
        naming.is_empty(),
        "processes still name the base: {naming:?}"
    );
}
