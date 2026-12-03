//! Unit tests of `browser`.

use super::*;
use serde_json::Value;

// ---- a fake CDP peer ----

use crate::discover::ChromeVersion;
use crate::testkit::{done, fake_peer, fake_peer_with, ok};
use std::sync::Mutex;

#[tokio::test]
async fn a_starting_page_that_appears_late_is_waited_for() {
    let calls = Arc::new(Mutex::new(0_u32));
    let c = calls.clone();
    let (cdp, peer) = fake_peer(move |cmd| {
        let mut n = c.lock().unwrap();
        *n += 1;
        let infos = if *n < 3 {
            json!({"targetInfos": [{"targetId": "U", "type": "browser_ui", "url": "chrome://x/"}]})
        } else {
            json!({"targetInfos": [
                {"targetId": "U", "type": "browser_ui", "url": "chrome://x/"},
                {"targetId": "P", "type": "page", "url": "about:blank"}]})
        };
        vec![ok(cmd, &infos)]
    });
    let id = wait_for_the_starting_page(&cdp, Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(id, "P");
    assert_eq!(
        *calls.lock().unwrap(),
        3,
        "it polled until the page appeared"
    );
    done(&cdp, peer);
}

#[tokio::test]
async fn a_starting_page_that_never_appears_fails_naming_the_targets_after_the_guard() {
    let (cdp, peer) = fake_peer(|cmd| {
        vec![ok(
            cmd,
            &json!({"targetInfos": [{"targetId": "U", "type": "browser_ui", "url": "chrome://x/"}]}),
        )]
    });
    let err = wait_for_the_starting_page(&cdp, Duration::from_millis(150))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::StartingTargets { listed } if listed.contains("browser_ui chrome://x/")),
        "{err}"
    );
    done(&cdp, peer);
}

#[tokio::test]
async fn two_starting_pages_fail_at_once_without_waiting() {
    let calls = Arc::new(Mutex::new(0_u32));
    let c = calls.clone();
    let (cdp, peer) = fake_peer(move |cmd| {
        *c.lock().unwrap() += 1;
        vec![ok(
            cmd,
            &json!({"targetInfos": [
            {"targetId": "A", "type": "page", "url": "about:blank"},
            {"targetId": "B", "type": "page", "url": "about:blank"}]}),
        )]
    });
    let err = wait_for_the_starting_page(&cdp, Duration::from_secs(30))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::StartingTargets { .. }), "{err}");
    assert_eq!(*calls.lock().unwrap(), 1);
    done(&cdp, peer);
}

// ---- Session ----

fn session_on(cdp: &Cdp) -> Session {
    Session::new(cdp.clone(), "S1".to_owned())
}

#[tokio::test]
async fn navigate_waits_for_the_load_event_of_its_own_session() {
    let (cdp, peer) = fake_peer(|cmd| {
        assert_eq!(cmd["sessionId"], "S1");
        assert_eq!(cmd["params"]["url"], "http://127.0.0.1:1/");
        vec![
            ok(cmd, &json!({"frameId": "F"})),
            // Another session's load must not satisfy the wait.
            json!({"method": "Page.loadEventFired", "sessionId": "OTHER", "params": {}}),
            json!({"method": "Page.loadEventFired", "sessionId": "S1", "params": {}}),
        ]
    });
    session_on(&cdp)
        .navigate("http://127.0.0.1:1/")
        .await
        .unwrap();
    done(&cdp, peer);
}

#[tokio::test]
async fn navigate_reports_chromes_error_text() {
    let (cdp, peer) =
        fake_peer(|cmd| vec![ok(cmd, &json!({"errorText": "net::ERR_NAME_NOT_RESOLVED"}))]);
    let err = session_on(&cdp)
        .navigate("http://foreign.test/")
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("net::ERR_NAME_NOT_RESOLVED"),
        "{err}"
    );
    done(&cdp, peer);
}

#[tokio::test]
async fn evaluate_returns_the_value_and_reports_a_thrown_exception() {
    let (cdp, peer) = fake_peer(|cmd| {
        let expr = cmd["params"]["expression"].as_str().unwrap();
        assert_eq!(cmd["params"]["returnByValue"], true);
        if expr == "boom" {
            vec![ok(
                cmd,
                &json!({"result": {"type": "object"}, "exceptionDetails": {"text": "Uncaught"}}),
            )]
        } else if expr == "nothing" {
            vec![ok(cmd, &json!({"result": {"type": "undefined"}}))]
        } else {
            vec![ok(
                cmd,
                &json!({"result": {"type": "string", "value": "title"}}),
            )]
        }
    });
    let s = session_on(&cdp);
    assert_eq!(s.evaluate("document.title").await.unwrap(), json!("title"));
    assert_eq!(s.evaluate("nothing").await.unwrap(), Value::Null);
    let err = s.evaluate("boom").await.unwrap_err();
    assert!(
        matches!(&err, Error::Protocol(m) if m.contains("Uncaught")),
        "{err}"
    );
    done(&cdp, peer);
}

// ---- stand-ins for Chrome: real processes, no Chrome needed ----

fn write_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// Answers the `--version` run like Chrome does; the rest of a script follows it.
const VERSION: &str = r#"for a in "$@"; do [ "$a" = "--version" ] && { echo 'Google Chrome 1.2.3.4'; exit 0; }; done"#;

fn env_for(tmp: &Path, chrome: &Path) -> BTreeMap<String, String> {
    [
        ("WARDENLENS_CHROME", chrome.to_str().unwrap()),
        ("PATH", "/usr/bin:/bin"),
        ("TMPDIR", tmp.to_str().unwrap()),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect()
}

fn leftovers(tmp: &Path) -> Vec<String> {
    std::fs::read_dir(tmp)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("wl-e2e-"))
        .collect()
}

fn install(chrome: &Path) -> ChromeInstall {
    ChromeInstall {
        path: chrome.to_path_buf(),
        version: ChromeVersion {
            full: "Google Chrome 1.2.3.4".to_owned(),
            numbers: [1, 2, 3, 4],
        },
    }
}

/// A started stand-in (no protocol bring-up) with every teardown bound set to `guard`.
fn started(tmp: &Path, chrome: &Path, guard: Duration) -> Browser {
    started_with(
        tmp,
        chrome,
        Guards {
            close_grace: guard,
            kill_wait: guard,
            join: guard,
            scan: guard,
            ..started_guards()
        },
    )
}

/// A started stand-in with explicit bounds: a test shortens only the one whose expiry is the behaviour
/// under test and keeps a generous guard on every success path (TEST-5).
fn started_with(tmp: &Path, chrome: &Path, guards: Guards) -> Browser {
    let dir = BrowserDir::create(tmp).unwrap();
    Browser::start(install(chrome), dir, &env_for(tmp, chrome), guards).unwrap()
}

const GENEROUS: Duration = Duration::from_secs(30);

/// Every bound generous.
fn started_guards() -> Guards {
    Guards {
        close_grace: GENEROUS,
        kill_wait: GENEROUS,
        join: GENEROUS,
        scan: GENEROUS,
        launch: GENEROUS,
        version: GENEROUS,
        stderr_grace: GENEROUS,
        exit_grace: GENEROUS,
    }
}

#[tokio::test]
async fn a_missing_chrome_variable_fails_naming_it_and_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_for(tmp.path(), Path::new("/nonexistent/chrome"));
    let err = Browser::launch_inner(env, Guards::default())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::ChromeVariable { .. }), "{err}");
    assert!(
        err.to_string()
            .contains("WARDENLENS_CHROME=/nonexistent/chrome"),
        "{err}"
    );
    assert!(leftovers(tmp.path()).is_empty());
}

#[tokio::test]
async fn a_chrome_that_exits_early_is_reported_with_its_exit_status_and_stderr_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(
        tmp.path(),
        "chrome",
        &format!("{VERSION}\necho 'fatal: no display' >&2\nexit 3"),
    );
    let err = Browser::launch_inner(env_for(tmp.path(), &chrome), started_guards())
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::Closed(_)), "{msg}");
    assert!(msg.contains("exit status: 3"), "{msg}");
    assert!(msg.contains("fatal: no display"), "{msg}");
    assert!(
        leftovers(tmp.path()).is_empty(),
        "the directory was removed"
    );
}

#[tokio::test]
async fn a_chrome_whose_command_line_differs_is_killed_and_its_directory_removed() {
    let tmp = tempfile::tempdir().unwrap();
    // Answers Browser.getVersion (id 1), then waits for its stdin to close. Run as a script, its
    // /proc cmdline starts with the script path, so argv[1..] differs from the committed list.
    let chrome = write_script(
        tmp.path(),
        "chrome",
        &format!("{VERSION}\nprintf '{{\"id\":1,\"result\":{{}}}}\\0' >&4\nread x <&3"),
    );
    let err = Browser::launch_inner(env_for(tmp.path(), &chrome), started_guards())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::CommandLineMismatch { index: 0, expected: Some(e), found: Some(f) }
            if e == "--headless=new" && f.ends_with("/chrome")),
        "{err}"
    );
    assert!(
        leftovers(tmp.path()).is_empty(),
        "teardown removed the directory"
    );
}

#[tokio::test]
async fn teardown_asks_chrome_to_close_removes_the_directory_and_leaves_no_process() {
    let tmp = tempfile::tempdir().unwrap();
    // Exits as soon as the first byte of Browser.close arrives on fd 3.
    let chrome = write_script(tmp.path(), "chrome", "head -c 1 <&3 >/dev/null");
    let mut b = started(tmp.path(), &chrome, Duration::from_secs(30));
    let (dir, diag) = (b.dir().to_path_buf(), b.diag.clone());
    let (failure, stuck) = b.run_teardown().await;
    assert!(failure.is_none(), "{failure:?}");
    assert!(stuck.is_empty(), "every thread ended: {stuck:?}");
    assert!(!dir.exists());
    assert_eq!(
        diag.exit_status().as_deref(),
        Some("exit status: 0"),
        "it closed itself, no kill"
    );
    assert!(crate::procfs::pids_naming(&dir).unwrap().is_empty());
}

#[tokio::test]
async fn teardown_kills_a_chrome_that_ignores_browser_close() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "read x <&3");
    // The expiry of close_grace is the branch under test (Chrome ignores Browser.close); every other
    // bound is generous.
    let mut b = started_with(
        tmp.path(),
        &chrome,
        Guards {
            close_grace: Duration::from_millis(200),
            ..started_guards()
        },
    );
    let (dir, diag) = (b.dir().to_path_buf(), b.diag.clone());
    let (failure, stuck) = b.run_teardown().await;
    assert!(failure.is_none(), "{failure:?}");
    assert!(stuck.is_empty(), "every thread ended: {stuck:?}");
    assert!(!dir.exists());
    assert!(
        diag.exit_status().unwrap().contains("signal: 9"),
        "{:?}",
        diag.exit_status()
    );
}

#[tokio::test]
async fn teardown_fails_naming_the_directory_and_the_pid_of_a_process_that_still_names_it() {
    let tmp = tempfile::tempdir().unwrap();
    // A background shell that names a file inside the directory (it blocks opening a fifo, so it has no
    // child to leak) and holds no pipe of ours.
    let chrome = write_script(
        tmp.path(),
        "chrome",
        r#"mkfifo "$TMPDIR/f"
/bin/sh -c 'read x < "$0"' "$TMPDIR/f" </dev/null >/dev/null 2>&1 3<&- 4<&- &
head -c 1 <&3 >/dev/null"#,
    );
    // The scan guard expiring is the behaviour under test; the stand-in exits on Browser.close, so the
    // close grace and the joins are success paths and stay generous.
    let b = started_with(
        tmp.path(),
        &chrome,
        Guards {
            scan: Duration::from_millis(500),
            ..started_guards()
        },
    );
    let dir = b.dir().to_path_buf();
    let result = b.teardown().await;
    // Clean up the orphan the stand-in left behind before any assertion can end the test early.
    for pid in crate::procfs::pids_naming(&dir).unwrap() {
        let _killed = std::process::Command::new("kill")
            .arg(pid.to_string())
            .status();
    }
    let err = result.unwrap_err();
    let Error::ProcessesRemain {
        dir: named, pids, ..
    } = &err
    else {
        panic!("{err}");
    };
    assert_eq!(named, &dir);
    assert!(!pids.is_empty());
    assert!(err.to_string().contains(dir.to_str().unwrap()), "{err}");
    assert!(
        !dir.exists(),
        "the directory is still removed on a best-effort basis"
    );
}

#[tokio::test]
async fn teardown_fails_naming_the_path_when_the_directory_is_still_there_after_the_repeat() {
    if rustix::process::geteuid().is_root() {
        return; // root can remove anything: the failure cannot be provoked
    }
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "head -c 1 <&3 >/dev/null");
    let b = started(tmp.path(), &chrome, Duration::from_secs(30));
    let dir = b.dir().to_path_buf();
    let locked = dir.join("profile/locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("f"), b"x").unwrap();
    let _restore = RestorePerms(locked.clone());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let err = b.teardown().await.unwrap_err();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(&err, Error::DirRemains { dir: d, .. } if d == &dir)
            && err.to_string().contains(dir.to_str().unwrap()),
        "{err}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn dropping_without_teardown_kills_chrome_and_does_not_block_or_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "read x <&3");
    let b = started(tmp.path(), &chrome, Duration::from_secs(30));
    let (dir, diag) = (b.dir().to_path_buf(), b.diag.clone());
    drop(b);
    // A hang guard only: the waiter thread reports the status as soon as the kill lands.
    let status = diag.wait_exit(Duration::from_secs(30)).unwrap();
    assert!(status.contains("signal: 9"), "{status}");
    assert!(
        dir.exists(),
        "Drop leaves the directory to the next run's cleanup"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn teardown_after_a_chrome_that_already_died_still_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "exit 0");
    let b = started(tmp.path(), &chrome, Duration::from_secs(30));
    let dir = b.dir().to_path_buf();
    b.diag.wait_exit(Duration::from_secs(30)).unwrap();
    b.teardown().await.unwrap();
    assert!(!dir.exists());
}

#[tokio::test]
async fn join_bounded_reports_a_finished_thread_true_and_a_stuck_one_false() {
    let done = std::thread::spawn(|| {});
    assert!(join_bounded(done, Duration::from_secs(30)).await);
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let stuck = std::thread::spawn(move || {
        let _ = wait.recv();
    });
    assert!(!join_bounded(stuck, Duration::from_millis(100)).await);
    drop(release); // lets the detached thread end
}

// ---- the waiter's exit handling ----

#[tokio::test]
async fn the_waiter_fails_the_commands_only_after_the_stderr_drain_ended() {
    let diag = Arc::new(Diagnostics::new());
    let (cdp, peer) = fake_peer_with(diag.clone(), |_cmd| Vec::new());
    // A hang guard: the drain end below releases the wait at once.
    let waiter = {
        let (diag, cdp) = (diag.clone(), cdp.clone());
        std::thread::spawn(move || {
            on_child_exit(
                "exit status: 3".to_owned(),
                &diag,
                &cdp,
                Duration::from_secs(30),
            )
        })
    };
    // The status is known, but the drain has not ended: the connection must still be open.
    diag.wait_exit(Duration::from_secs(30)).unwrap();
    assert!(
        cdp.closed_cause().is_none(),
        "closed before stderr was drained"
    );
    diag.push_line("fatal: late line");
    diag.set_stderr_done();
    assert!(waiter.join().unwrap(), "the drain had finished");
    let cause = cdp.closed_cause().unwrap();
    assert!(
        cause.contains("exit status: 3") && cause.contains("fatal: late line"),
        "{cause}"
    );
    done(&cdp, peer);
}

#[tokio::test]
async fn the_waiter_gives_up_on_a_drain_that_never_ends_and_still_fails_the_commands() {
    let diag = Arc::new(Diagnostics::new());
    let (cdp, peer) = fake_peer_with(diag.clone(), |_cmd| Vec::new());
    assert!(!on_child_exit(
        "signal: 9".to_owned(),
        &diag,
        &cdp,
        Duration::from_millis(50)
    ));
    assert!(cdp.closed_cause().unwrap().contains("signal: 9"));
    done(&cdp, peer);
}

#[tokio::test]
async fn a_command_line_mismatch_kills_chrome_at_once_without_a_teardown() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "read x <&3");
    let b = started(tmp.path(), &chrome, Duration::from_secs(30));
    // The script's own path leads its /proc cmdline, so this is a mismatch.
    let err = b.check_command_line().unwrap_err();
    assert!(matches!(err, Error::CommandLineMismatch { .. }), "{err}");
    // A hang guard only: the waiter reports the status as soon as the kill lands.
    let status = b.diag.wait_exit(Duration::from_secs(30)).unwrap();
    assert!(status.contains("signal: 9"), "{status}");
    let _ = b.teardown().await;
}

#[tokio::test]
async fn a_chrome_that_never_answers_is_a_launch_timeout_naming_the_guard_and_the_tail() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "echo 'starting' >&2\nread x <&3");
    // The launch guard expiring is the behaviour under test; the stand-in ignores Browser.close, so
    // the close grace is short too, and the rest is generous.
    let mut b = started_with(
        tmp.path(),
        &chrome,
        Guards {
            launch: Duration::from_millis(300),
            close_grace: Duration::from_millis(200),
            ..started_guards()
        },
    );
    let err = b.bring_up().await.unwrap_err();
    assert!(
        matches!(&err, Error::LaunchTimeout { guard, .. } if *guard == Duration::from_millis(300)),
        "{err}"
    );
    assert!(err.to_string().contains("300ms"), "{err}");
    let _ = b.teardown().await;
}

#[tokio::test]
async fn reading_the_command_line_of_a_process_that_is_gone_is_a_proc_read_error() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "exit 0");
    let b = started(tmp.path(), &chrome, Duration::from_secs(30));
    b.diag.wait_exit(Duration::from_secs(30)).unwrap(); // reaped: /proc/<pid> is gone
    let err = b.check_command_line().unwrap_err();
    assert!(
        matches!(&err, Error::ProcRead { pid, source } if *pid == b.pid() && source.kind() == std::io::ErrorKind::NotFound),
        "{err}"
    );
    let _ = b.teardown().await;
}

// ---- stopping the child: kill only when needed, report when the kill does not help ----

fn exit_channel() -> (
    tokio::sync::watch::Sender<bool>,
    tokio::sync::watch::Receiver<bool>,
) {
    tokio::sync::watch::channel(false)
}

#[tokio::test(start_paused = true)]
async fn a_child_that_exits_within_the_guard_is_not_killed() {
    let (tx, rx) = exit_channel();
    tx.send_replace(true);
    let kills = std::cell::Cell::new(0);
    let failure = stop_child(
        rx,
        || kills.set(kills.get() + 1),
        Duration::from_secs(2),
        Duration::from_secs(3),
    )
    .await;
    assert!(failure.is_none());
    assert_eq!(kills.get(), 0, "no kill when the exit was reported in time");
}

#[tokio::test(start_paused = true)]
async fn a_child_that_exits_only_after_the_kill_is_killed_once_and_is_not_an_error() {
    let (tx, rx) = exit_channel();
    let kills = std::cell::Cell::new(0);
    let failure = stop_child(
        rx,
        || {
            kills.set(kills.get() + 1);
            tx.send_replace(true); // the kill lands: the waiter reports the exit
        },
        Duration::from_secs(2),
        Duration::from_secs(3),
    )
    .await;
    assert!(failure.is_none());
    assert_eq!(kills.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_child_that_survives_the_kill_is_an_exit_timeout_after_the_close_grace_plus_the_kill_wait()
 {
    let (_tx, rx) = exit_channel();
    let started = tokio::time::Instant::now();
    let kills = std::cell::Cell::new(0);
    let failure = stop_child(
        rx,
        || kills.set(kills.get() + 1),
        Duration::from_secs(2),
        Duration::from_secs(3),
    )
    .await;
    assert!(
        matches!(failure, Some(Error::ExitTimeout { guard }) if guard == Duration::from_secs(3)),
        "{failure:?}"
    );
    assert_eq!(kills.get(), 1);
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(5),
        "the close grace before the kill, the kill wait after"
    );
}

// ---- adversary r1: a helper that outlives Chrome holds the pipes ----

/// The wrapper case of ADR 0011 section 2: a helper that outlives Chrome holds the pipe ends (fd 2, 3
/// and 4), and Chrome ignores `Browser.close`. Teardown must still end within its guards, kill Chrome,
/// report the stuck threads without failing, and remove the directory. Two bounds are short because
/// their expiry IS the behaviour (the close grace, and the join of the reader the helper keeps open);
/// the rest is generous. The wait for the helper is a condition wait under a generous guard.
#[tokio::test]
async fn adv_teardown_is_bounded_when_chrome_ignores_close_and_a_helper_holds_the_pipes() {
    let tmp = tempfile::tempdir().unwrap();
    let record = tmp.path().join("helper.pid");
    let chrome = write_script(
        tmp.path(),
        "chrome",
        &format!("sleep 30 &\necho $! > '{}'\nread x <&3", record.display()),
    );
    let mut b = started_with(
        tmp.path(),
        &chrome,
        Guards {
            close_grace: Duration::from_millis(200),
            join: Duration::from_millis(300),
            ..started_guards()
        },
    );
    let (dir, diag) = (b.dir().to_path_buf(), b.diag.clone());
    let helper = tokio::time::timeout(GENEROUS, async {
        loop {
            if let Ok(t) = std::fs::read_to_string(&record)
                && let Ok(pid) = t.trim().parse::<u32>()
            {
                return pid;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (failure, stuck) = tokio::time::timeout(GENEROUS, b.run_teardown())
        .await
        .unwrap();
    let _killed = std::process::Command::new("kill")
        .arg(helper.to_string())
        .status();
    assert!(failure.is_none(), "{failure:?}");
    assert!(stuck.contains(&"reader"), "{stuck:?}");
    assert!(!dir.exists());
    assert!(
        diag.exit_status().unwrap().contains("signal: 9"),
        "{:?}",
        diag.exit_status()
    );
}

// ---- the environment: a set variable is never silently unset ----

fn os(s: &[u8]) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(s.to_vec())
}

#[test]
fn a_set_but_non_utf8_chrome_variable_is_an_error_naming_it() {
    let err = env_from_os([(os(b"WARDENLENS_CHROME"), os(b"/x/\xff"))]).unwrap_err();
    assert!(
        matches!(
            &err,
            Error::ChromeVariable {
                problem: crate::error::FileProblem::NotUtf8,
                ..
            }
        ),
        "{err}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("WARDENLENS_CHROME") && !msg.contains("is not set"),
        "{msg}"
    );
}

#[test]
fn a_non_utf8_path_is_an_error_not_a_dropped_variable() {
    let err = env_from_os([(os(b"PATH"), os(b"/usr/bin:\xff"))]).unwrap_err();
    assert!(
        matches!(err, Error::NonUtf8Variable { name: "PATH" }),
        "{err}"
    );
    assert!(err.to_string().contains("PATH"));
}

#[test]
fn other_non_utf8_entries_are_skipped_and_utf8_ones_kept_including_an_empty_chrome_value() {
    let map = env_from_os([
        (os(b"WARDENLENS_CHROME"), os(b"")),
        (os(b"PATH"), os(b"/usr/bin")),
        (os(b"LANG"), os(b"\xfe")),
        (os(b"\xfeKEY"), os(b"v")),
        (os(b"TMPDIR"), os(b"/t")),
    ])
    .unwrap();
    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
    assert_eq!(keys, ["PATH", "TMPDIR", "WARDENLENS_CHROME"]);
    assert_eq!(map["WARDENLENS_CHROME"], "", "set but empty is still set");
}

// ---- the start-up cleanup is wired into prepare ----

#[test]
fn prepare_runs_the_cleanup_after_the_own_directory_exists_and_removes_only_dead_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let dead = tmp.path().join("wl-e2e-1-deadbeef");
    std::fs::create_dir(&dead).unwrap();
    std::fs::write(dead.join("harness.pid"), format!("{} 1\n", u32::MAX)).unwrap();
    let young = tmp.path().join("wl-e2e-2-youngone");
    std::fs::create_dir(&young).unwrap();
    let chrome = write_script(tmp.path(), "chrome", "echo 'Google Chrome 1.2.3.4'");
    let calls = std::cell::Cell::new(0);
    let (install, dir) = prepare_with(
        &env_for(tmp.path(), &chrome),
        started_guards(),
        Path::new(crate::layout::FALLBACK_BASE),
        |base| {
            calls.set(calls.get() + 1);
            assert_eq!(base, tmp.path());
            let own: Vec<_> = leftovers(base)
                .into_iter()
                .filter(|n| n.starts_with(&format!("wl-e2e-{}-", std::process::id())))
                .collect();
            assert_eq!(
                own.len(),
                1,
                "the own directory exists before the cleanup runs: {own:?}"
            );
            assert!(base.join(&own[0]).join("harness.pid").is_file());
            crate::layout::cleanup_stale_now(base);
        },
    )
    .unwrap();
    assert_eq!(calls.get(), 1);
    assert!(!dead.exists(), "the dead harness's directory was removed");
    assert!(young.exists(), "a young directory without a pid file stays");
    assert!(dir.dir.exists(), "the new browser directory stays");
    assert_eq!(install.version.full, "Google Chrome 1.2.3.4");
    dir.remove().unwrap();
}

// ---- the command-line check at its edges ----

#[test]
fn a_command_line_at_the_read_cap_cannot_be_compared_and_one_byte_less_can() {
    let exp = vec!["--a".to_owned()];
    let raw = b"c\0--a\0";
    let len = u64::try_from(raw.len()).unwrap();
    verify_command_line(7, raw, len + 1, &exp).unwrap();
    let err = verify_command_line(7, raw, len, &exp).unwrap_err();
    assert!(
        matches!(err, Error::CmdlineTooLong { pid: 7, cap } if cap == len),
        "{err}"
    );
    assert!(err.to_string().contains("Chrome was killed"));
}

#[tokio::test]
async fn an_over_long_command_line_kills_chrome_like_a_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "read x <&3");
    let b = started(tmp.path(), &chrome, GENEROUS);
    let err = b.check_command_line_with(10).unwrap_err();
    assert!(
        matches!(err, Error::CmdlineTooLong { cap: 10, .. }),
        "{err}"
    );
    let status = b.diag.wait_exit(GENEROUS).unwrap();
    assert!(status.contains("signal: 9"), "{status}");
    let _ = b.teardown().await;
}

#[test]
fn the_exe_of_a_real_binary_must_be_the_validated_file_and_a_wrapper_is_not_checked() {
    let want = Path::new("/opt/google/chrome/chrome");
    check_exe(Some(want), Ok(want.to_path_buf())).unwrap();
    let err = check_exe(Some(want), Ok("/bin/sh".into())).unwrap_err();
    assert!(
        matches!(&err, Error::ExeMismatch { found, .. } if found == "/bin/sh"),
        "{err}"
    );
    let err = check_exe(
        Some(want),
        Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
    )
    .unwrap_err();
    assert!(err.to_string().contains("unreadable"), "{err}");
    // A wrapper script: exe is the interpreter, so nothing is compared.
    check_exe(None, Ok("/bin/sh".into())).unwrap();
}

// ---- a start that fails half way ----

#[test]
fn abandon_kills_the_child_and_removes_the_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "read x <&3");
    let dir = BrowserDir::create(tmp.path()).unwrap();
    let crate::launch::Spawned {
        mut child, killer, ..
    } = crate::launch::spawn_chrome(&chrome, &dir, &BTreeMap::new()).unwrap();
    abandon(&killer, &dir);
    let status = child.wait().unwrap();
    assert!(!status.success());
    assert!(!dir.dir.exists());
}

#[test]
fn a_thread_that_cannot_start_names_its_role_and_the_os_cause() {
    let err = Error::Thread {
        name: "chrome-stderr",
        source: std::io::Error::from(std::io::ErrorKind::WouldBlock),
    };
    let msg = err.to_string();
    assert!(
        msg.contains("chrome-stderr") && msg.contains("thread"),
        "{msg}"
    );
    let ok = spawn_thread("t", || {}).unwrap();
    ok.join().unwrap();
}

// ---- remove, check, and repeat once ----

#[tokio::test]
async fn a_directory_that_resists_the_first_removal_is_removed_by_the_repeat() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = BrowserDir::create(tmp.path()).unwrap();
    let locked = dir.profile.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("f"), b"x").unwrap();
    let _restore = RestorePerms(locked.clone());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let scans = std::cell::Cell::new(0);
    let survivors = clear_dir(&dir, || {
        scans.set(scans.get() + 1);
        if scans.get() == 2 {
            // Between the passes the obstacle goes away.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        async { Ok(Vec::new()) }
    })
    .await;
    assert!(survivors.is_empty());
    assert_eq!(
        scans.get(),
        2,
        "the scan and the removal were repeated once"
    );
    assert!(!dir.dir.exists(), "the second pass removed it");
}

#[tokio::test]
async fn a_directory_removed_at_the_first_pass_is_not_scanned_again_and_survivors_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = BrowserDir::create(tmp.path()).unwrap();
    let scans = std::cell::Cell::new(0);
    let survivors = clear_dir(&dir, || {
        scans.set(scans.get() + 1);
        async { Ok(vec![4242]) }
    })
    .await;
    assert_eq!(scans.get(), 1);
    assert_eq!(survivors, [4242]);
    assert!(!dir.dir.exists());
}

#[tokio::test(start_paused = true)]
async fn browser_close_is_waited_for_exactly_the_close_grace_and_its_command_is_sent() {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s = seen.clone();
    let (cdp, peer) = fake_peer(move |cmd| {
        s.lock()
            .unwrap()
            .push(cmd["method"].as_str().unwrap().to_owned());
        Vec::new() // Chrome never answers
    });
    let began = tokio::time::Instant::now();
    request_close(&cdp, Duration::from_millis(200)).await;
    assert_eq!(began.elapsed(), Duration::from_millis(200));
    done(&cdp, peer);
    assert_eq!(*seen.lock().unwrap(), ["Browser.close"]);
}

// ---- adversary r2 ----

/// SEC-10: target data from the CDP peer reaches the developer's terminal through
/// `Error::UnexpectedTarget`; like the stderr tail it must not carry raw control characters.
/// ADR 0011 section 2 teardown step (1): "send `Browser.close` and give it 5 s, then kill Chrome if it is
/// still there", and `Guards::close_grace` is the one budget for the answer and the exit. The adversary's
/// real-clock test (`adv2_a_chrome_that_ignores_browser_close_is_killed_after_one_close_grace_not_two`)
/// measured the kill instant with a 2 s grace; this is the same property on a paused clock, so it is
/// exact and costs nothing: a Chrome that neither answers nor exits is killed after ONE close grace
/// (200 ms), then the kill wait (300 ms) is spent, and the whole takes exactly 500 ms, not 700 ms.
#[tokio::test(start_paused = true)]
async fn a_chrome_that_neither_answers_nor_exits_is_killed_after_one_close_grace_not_two() {
    let (_tx, rx) = exit_channel();
    let (cdp, peer) = fake_peer(|_cmd| Vec::new());
    let kills = std::cell::Cell::new(None);
    let began = tokio::time::Instant::now();
    let failure = close_and_stop(
        &cdp,
        rx,
        || kills.set(Some(began.elapsed())),
        Duration::from_millis(200),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(
        kills.get(),
        Some(Duration::from_millis(200)),
        "killed after one close grace"
    );
    assert!(
        matches!(failure, Some(Error::ExitTimeout { .. })),
        "{failure:?}"
    );
    assert_eq!(began.elapsed(), Duration::from_millis(500));
    done(&cdp, peer);
}

/// The answer arrives at a set virtual time (150 ms of a 200 ms grace): the exit then has the 50 ms that
/// are left, so the kill comes at exactly 200 ms. A mutant that spends the grace twice (the exit waits a
/// full grace after the answer) kills at 350 ms; one that forgets the answer's time at 500 ms.
#[tokio::test(start_paused = true)]
async fn an_answered_close_leaves_only_the_rest_of_the_grace_for_the_exit() {
    let (_tx, rx) = exit_channel();
    let kills = std::cell::Cell::new(None);
    let began = tokio::time::Instant::now();
    let failure = close_and_stop_with(
        tokio::time::sleep(Duration::from_millis(150)),
        rx,
        || kills.set(Some(began.elapsed())),
        Duration::from_millis(200),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(
        kills.get(),
        Some(Duration::from_millis(200)),
        "killed after the one close grace, counted from the request"
    );
    assert!(
        matches!(failure, Some(Error::ExitTimeout { .. })),
        "{failure:?}"
    );
    assert_eq!(began.elapsed(), Duration::from_millis(500));
}

/// The grace is already spent when the answer comes (a request that took the whole 200 ms): the exit
/// gets nothing more and the kill is at once, not another grace later.
#[tokio::test(start_paused = true)]
async fn an_answer_that_spent_the_whole_grace_is_followed_by_the_kill_at_once() {
    let (_tx, rx) = exit_channel();
    let kills = std::cell::Cell::new(None);
    let began = tokio::time::Instant::now();
    let _failure = close_and_stop_with(
        tokio::time::sleep(Duration::from_millis(250)),
        rx,
        || kills.set(Some(began.elapsed())),
        Duration::from_millis(200),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(kills.get(), Some(Duration::from_millis(250)));
}

// ---- the exe wiring, hermetic base, task errors ----

#[test]
fn the_expected_exe_is_the_validated_path_for_an_elf_and_none_for_a_script() {
    let sh = std::fs::canonicalize("/bin/sh").unwrap();
    assert_eq!(
        expected_exe(&install(&sh)),
        Some(sh.as_path()),
        "an ELF binary"
    );
    let tmp = tempfile::tempdir().unwrap();
    let script = write_script(tmp.path(), "chrome", "exit 0");
    assert_eq!(expected_exe(&install(&script)), None, "a #! wrapper");
}

#[test]
fn prepare_without_tmpdir_in_the_map_uses_the_fallback_base_not_the_process_temp_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let fallback = tempfile::tempdir().unwrap();
    let chrome = write_script(tmp.path(), "chrome", "echo 'Google Chrome 1.2.3.4'");
    let mut env = env_for(tmp.path(), &chrome);
    env.remove("TMPDIR");
    let (_install, dir) = prepare_with(&env, started_guards(), fallback.path(), |_| {}).unwrap();
    let parent = dir.dir.parent().unwrap().to_path_buf();
    dir.remove().unwrap();
    // The fallback is a directory that is neither the map's `TMPDIR` nor the process's temp dir.
    assert_ne!(fallback.path(), std::env::temp_dir());
    assert_eq!(parent, fallback.path());
}

#[test]
fn the_production_fallback_base_is_tmp() {
    assert_eq!(crate::layout::FALLBACK_BASE, "/tmp");
}

#[test]
fn a_failed_preparation_task_has_its_own_error() {
    let msg = Error::PrepareTask("task 3 panicked".to_owned()).to_string();
    assert!(
        msg.contains("preparation task") && msg.contains("task 3 panicked"),
        "{msg}"
    );
}

/// Restores a directory's permissions when dropped, so a failing test never leaves a 0500 directory
/// behind for the temp-dir cleanup to trip over.
struct RestorePerms(std::path::PathBuf);

impl Drop for RestorePerms {
    fn drop(&mut self) {
        let _restored = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

#[tokio::test]
async fn a_navigation_error_text_and_url_with_terminal_controls_are_not_printed_raw() {
    let (cdp, peer) =
        fake_peer(|cmd| vec![ok(cmd, &json!({"errorText": "net::ERR\r\u{1b}[2K\u{7}"}))]);
    let err = session_on(&cdp)
        .navigate("http://x/\u{1b}]0;t\u{7}")
        .await
        .unwrap_err();
    done(&cdp, peer);
    let msg = err.to_string();
    assert!(matches!(err, Error::Protocol(_)), "{msg:?}");
    assert!(msg.contains("net::ERR"), "{msg:?}");
    assert!(!msg.chars().any(char::is_control), "{msg:?}");
}

#[test]
fn the_starting_targets_listing_escapes_controls_from_the_peer() {
    let t = serde_json::json!({"targetInfos": [
        {"targetId": "A", "type": "page", "url": "u\u{1b}[2K"},
        {"targetId": "B", "type": "page", "url": "v\r"}]});
    let err = crate::targets::single_page(&t).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::StartingTargets { .. }), "{msg:?}");
    assert!(!msg.chars().any(char::is_control), "{msg:?}");
}

// ---- adversary r3 ----

/// `/proc/<pid>/exe` names whatever file the process runs; it ends up in a failure message printed to a
/// terminal like the peer texts that round 2 escaped, so its control characters must not reach it raw.
#[test]
fn adv3_an_exe_mismatch_does_not_print_control_characters_from_the_running_path_raw() {
    let expected = Path::new("/opt/chrome/chrome");
    let err = check_exe(
        Some(expected),
        Ok(std::path::PathBuf::from(
            "/tmp/x\u{1b}]0;owned\u{7}\r\u{1b}[2Ky",
        )),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::ExeMismatch { .. }), "{msg:?}");
    assert!(!msg.chars().any(char::is_control), "{msg:?}");
}

#[test]
fn the_settled_guards_are_the_production_ones_except_the_two_message_waits() {
    let (settled, production) = (Guards::settled(), Guards::default());
    assert_eq!(settled.stderr_grace, Duration::from_secs(30));
    assert_eq!(settled.exit_grace, Duration::from_secs(30));
    // Every other bound is the production one: a hang would still be caught as in production.
    assert_eq!(settled.close_grace, production.close_grace);
    assert_eq!(settled.kill_wait, production.kill_wait);
    assert_eq!(settled.join, production.join);
    assert_eq!(settled.scan, production.scan);
    assert_eq!(settled.launch, production.launch);
    assert_eq!(settled.version, production.version);
    assert_eq!(production.stderr_grace, STDERR_GRACE);
    assert_eq!(production.exit_grace, EXIT_GRACE);
}

#[test]
fn an_exe_that_cannot_be_read_is_escaped_in_the_mismatch_too() {
    let err = check_exe(
        Some(Path::new("/opt/chrome/chrome")),
        Err(std::io::Error::other("x\u{1b}[2Ky\u{202e}z")),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        !msg.chars().any(char::is_control) && !msg.contains('\u{202e}'),
        "{msg:?}"
    );
    assert!(msg.contains("unreadable"), "{msg}");
}

// ---- the end-of-test check ----

mod check_layers {
    use super::*;
    use crate::report::Violation;
    use crate::session::Session;

    /// The answer to the browser round trip arrives with a violation event in front of it: the check
    /// must read the log after the round trip, so it sees the entry.
    #[tokio::test]
    async fn the_log_is_read_after_the_round_trips_not_before() {
        let layers = Layers::new();
        let handler_report = layers.report().clone();
        let (cdp, peer) = fake_peer(|cmd| match cmd["method"].as_str() {
            Some("Browser.getVersion") => vec![
                json!({"method": "Test.violation", "params": {}}),
                ok(cmd, &json!({})),
            ],
            _ => vec![ok(cmd, &json!({"result": {"value": 0}}))],
        });
        cdp.on_event("Test.violation", move |_| {
            handler_report.add(Violation::WindowOpen {
                url: "u".to_owned(),
            });
        });
        let page = Session::new(cdp.clone(), "S".to_owned());
        let err = fence_and_check(&cdp, &page, &layers).await.unwrap_err();
        assert!(matches!(err, Error::Violations { .. }), "{err}");
        done(&cdp, peer);
    }

    /// The round trips come first, in this order, on the browser connection and then on the page.
    #[tokio::test]
    async fn the_round_trips_are_one_on_the_browser_and_one_on_the_page() {
        let seen = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let s = seen.clone();
        let (cdp, peer) = fake_peer(move |cmd| {
            s.lock().unwrap().push((
                cmd["method"].as_str().unwrap().to_owned(),
                cmd["sessionId"].as_str().map(str::to_owned),
            ));
            vec![ok(cmd, &json!({"result": {"value": 0}}))]
        });
        let page = Session::new(cdp.clone(), "S1".to_owned());
        fence_and_check(&cdp, &page, &Layers::new()).await.unwrap();
        done(&cdp, peer);
        assert_eq!(
            *seen.lock().unwrap(),
            [
                ("Browser.getVersion".to_owned(), None),
                ("Runtime.evaluate".to_owned(), Some("S1".to_owned()))
            ]
        );
    }

    #[tokio::test]
    async fn a_connection_that_is_gone_is_an_error_not_a_pass() {
        let (cdp, peer) = fake_peer(|cmd| vec![ok(cmd, &json!({"result": {"value": 0}}))]);
        cdp.shutdown();
        let page = Session::new(cdp.clone(), "S".to_owned());
        let err = fence_and_check(&cdp, &page, &Layers::new())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Closed(_)), "{err}");
        done(&cdp, peer);
    }

    #[tokio::test]
    async fn a_page_that_cannot_answer_is_an_error_not_a_pass() {
        let (cdp, peer) = fake_peer(|cmd| {
            if cmd["method"] == "Runtime.evaluate" {
                vec![ok(cmd, &json!({"exceptionDetails": {"text": "gone"}}))]
            } else {
                vec![ok(cmd, &json!({}))]
            }
        });
        let page = Session::new(cdp.clone(), "S".to_owned());
        let err = fence_and_check(&cdp, &page, &Layers::new())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Protocol(_)), "{err}");
        done(&cdp, peer);
    }

    /// A refused popup is round-tripped on its own session too; one that cannot answer is not an error.
    #[tokio::test]
    async fn every_refused_session_is_round_tripped_and_one_that_is_gone_does_not_fail_the_check() {
        let seen = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let s = seen.clone();
        let (cdp, peer) = fake_peer(move |cmd| {
            s.lock()
                .unwrap()
                .push(cmd["sessionId"].as_str().map(str::to_owned));
            if cmd["sessionId"] == "GONE" {
                vec![json!({"id": cmd["id"], "error": {"code": -32001, "message": "no session"}})]
            } else {
                vec![ok(cmd, &json!({"result": {"value": 0}}))]
            }
        });
        let layers = Layers::new();
        layers.note_refused_session("POP1");
        layers.note_refused_session("GONE");
        let page = Session::new(cdp.clone(), "S1".to_owned());
        fence_and_check(&cdp, &page, &layers).await.unwrap();
        done(&cdp, peer);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [
                None,
                Some("S1".to_owned()),
                Some("POP1".to_owned()),
                Some("GONE".to_owned())
            ]
        );
    }

    /// A refused session that never answers (a prerender, a paused popup) costs the fence bound and no
    /// more: the check still returns, and still reports what was recorded. Here the expiry **is** the
    /// behaviour, so the bound is short (50 ms) and the success path has a generous guard.
    #[tokio::test]
    async fn a_refused_session_that_never_answers_costs_only_the_fence_bound() {
        let (cdp, peer) = fake_peer(|cmd| {
            if cmd["sessionId"] == "SILENT" {
                Vec::new()
            } else {
                vec![ok(cmd, &json!({"result": {"value": 0}}))]
            }
        });
        let layers = Layers::new();
        layers.note_refused_session("SILENT");
        layers.report().add(Violation::WindowOpen {
            url: "u".to_owned(),
        });
        let page = Session::new(cdp.clone(), "S1".to_owned());
        let began = std::time::Instant::now();
        let fence = Duration::from_millis(50);
        let verdict = tokio::time::timeout(
            Duration::from_secs(30),
            fence_and_check_with(&cdp, &page, &layers, fence),
        )
        .await
        .expect("the fence never returned: the silent session held it");
        let took = began.elapsed();
        assert!(
            matches!(verdict, Err(Error::Violations { .. })),
            "{verdict:?}"
        );
        assert!(
            took >= fence,
            "the silent session was not waited for at all: {took:?}"
        );
        assert!(
            took < Duration::from_secs(10),
            "the 20 s command guard ran, not the fence: {took:?}"
        );
        done(&cdp, peer);
    }

    /// The end of the page's life: every refused popup is navigated first (best effort), then the adopted
    /// page, which waits for its load; all to `about:blank`.
    #[tokio::test]
    async fn the_pages_are_navigated_to_about_blank_popups_first_then_the_adopted_page() {
        let seen = Arc::new(Mutex::new(Vec::<(String, Option<String>, Value)>::new()));
        let s = seen.clone();
        let (cdp, peer) = fake_peer(move |cmd| {
            s.lock().unwrap().push((
                cmd["method"].as_str().unwrap().to_owned(),
                cmd["sessionId"].as_str().map(str::to_owned),
                cmd["params"].clone(),
            ));
            let mut out = vec![ok(cmd, &json!({}))];
            if cmd["method"] == "Page.navigate" && cmd["sessionId"] == "S1" {
                out.push(json!({"method": "Page.loadEventFired", "sessionId": "S1", "params": {}}));
            }
            out
        });
        let layers = Layers::new();
        layers.note_refused_session("POP1");
        layers.note_refused_session("POP2");
        let page = Session::new(cdp.clone(), "S1".to_owned());
        quiesce_pages(&page, &cdp, &layers).await.unwrap();
        done(&cdp, peer);
        let seen = seen.lock().unwrap().clone();
        let blank = json!({"url": "about:blank"});
        assert_eq!(
            seen,
            [
                (
                    "Page.navigate".to_owned(),
                    Some("POP1".to_owned()),
                    blank.clone()
                ),
                (
                    "Page.navigate".to_owned(),
                    Some("POP2".to_owned()),
                    blank.clone()
                ),
                ("Page.navigate".to_owned(), Some("S1".to_owned()), blank),
            ]
        );
    }

    /// A page that never loads `about:blank` is an error of the check, not a silent pass.
    #[tokio::test]
    async fn a_connection_that_is_gone_fails_the_quiesce() {
        let (cdp, peer) = fake_peer(|cmd| vec![ok(cmd, &json!({}))]);
        cdp.shutdown();
        let page = Session::new(cdp.clone(), "S1".to_owned());
        let err = quiesce_pages(&page, &cdp, &Layers::new())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Closed(_)), "{err}");
        done(&cdp, peer);
    }

    // ---- round 4: fail closed when a refused target cannot be held inert ----

    fn navigating_peer() -> (Cdp, std::thread::JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let s = seen.clone();
        let (cdp, peer) = fake_peer(move |cmd| {
            s.lock()
                .unwrap()
                .push(cmd["method"].as_str().unwrap().to_owned());
            let mut out = vec![ok(cmd, &json!({"result": {"value": 0}}))];
            if cmd["method"] == "Page.navigate" && cmd["sessionId"] == "S1" {
                out.push(json!({"method": "Page.loadEventFired", "sessionId": "S1", "params": {}}));
            }
            out
        });
        (cdp, peer, seen)
    }

    /// A worker that could not be held inert: the page is **not** navigated (that releases it), Chrome is
    /// killed after the round trips, and the recorded violations come back.
    #[tokio::test]
    async fn an_uninert_target_means_no_navigation_a_kill_after_the_fence_and_the_recorded_verdict()
    {
        let (cdp, peer, seen) = navigating_peer();
        let layers = Layers::new();
        layers.note_uninert("worker W1: Fetch.enable failed");
        layers.report().add(Violation::LayerSetup {
            kind: "worker".to_owned(),
            detail: "Fetch.enable".to_owned(),
        });
        let page = Session::new(cdp.clone(), "S1".to_owned());
        let kills = std::cell::Cell::new(0);
        let verdict = end_of_test(&cdp, &page, &layers, || kills.set(kills.get() + 1)).await;
        done(&cdp, peer);
        assert!(
            matches!(verdict, Err(Error::Violations { .. })),
            "{verdict:?}"
        );
        assert_eq!(kills.get(), 1);
        let seen = seen.lock().unwrap().clone();
        assert!(
            !seen.contains(&"Page.navigate".to_owned()),
            "the page was navigated: {seen:?}"
        );
        assert_eq!(
            seen,
            ["Browser.getVersion", "Runtime.evaluate"],
            "the fence ran, nothing else"
        );
        assert!(!layers.is_quiesced());
    }

    /// The kill comes after the fence, not before: the round trips need the live connection.
    #[tokio::test]
    async fn the_kill_of_an_uninert_target_comes_after_the_round_trips() {
        let (cdp, peer, seen) = navigating_peer();
        let layers = Layers::new();
        layers.note_uninert("x");
        let page = Session::new(cdp.clone(), "S1".to_owned());
        let at_kill = std::cell::RefCell::new(Vec::new());
        let seen2 = seen.clone();
        end_of_test(&cdp, &page, &layers, || {
            at_kill.replace(seen2.lock().unwrap().clone());
        })
        .await
        .unwrap();
        done(&cdp, peer);
        assert_eq!(
            *at_kill.borrow(),
            ["Browser.getVersion", "Runtime.evaluate"]
        );
    }

    /// The normal path: navigated, marked quiesced, no kill.
    #[tokio::test]
    async fn a_normal_end_navigates_marks_the_pages_quiesced_and_does_not_kill() {
        let (cdp, peer, seen) = navigating_peer();
        let layers = Layers::new();
        let page = Session::new(cdp.clone(), "S1".to_owned());
        let kills = std::cell::Cell::new(0);
        end_of_test(&cdp, &page, &layers, || kills.set(1))
            .await
            .unwrap();
        done(&cdp, peer);
        assert_eq!(kills.get(), 0);
        assert!(layers.is_quiesced());
        assert_eq!(
            seen.lock().unwrap().first().map(String::as_str),
            Some("Page.navigate")
        );
    }

    /// A navigation that fails: the check still runs, both come back, the pages are not quiesced.
    #[tokio::test]
    async fn a_failed_navigation_still_runs_the_check_returns_both_and_stays_not_quiesced() {
        let (cdp, peer) = fake_peer(|cmd| {
            if cmd["method"] == "Page.navigate" {
                vec![
                    json!({"id": cmd["id"], "error": {"code": -32000, "message": "cannot navigate"}}),
                ]
            } else {
                vec![ok(cmd, &json!({"result": {"value": 0}}))]
            }
        });
        let layers = Layers::new();
        layers.report().add(Violation::WindowOpen {
            url: "u".to_owned(),
        });
        let page = Session::new(cdp.clone(), "S1".to_owned());
        let err = end_of_test(&cdp, &page, &layers, || {}).await.unwrap_err();
        done(&cdp, peer);
        let msg = err.to_string();
        assert!(matches!(err, Error::Quiesce { .. }), "{msg}");
        assert!(
            msg.contains("cannot navigate") && msg.contains("window.open of u"),
            "{msg}"
        );
        assert!(!layers.is_quiesced());
        // And with nothing recorded the message says so.
        let (cdp, peer) = fake_peer(|cmd| {
            if cmd["method"] == "Page.navigate" {
                vec![json!({"id": cmd["id"], "error": {"code": -1, "message": "nope"}})]
            } else {
                vec![ok(cmd, &json!({"result": {"value": 0}}))]
            }
        });
        let page = Session::new(cdp.clone(), "S1".to_owned());
        let err = end_of_test(&cdp, &page, &Layers::new(), || {})
            .await
            .unwrap_err();
        done(&cdp, peer);
        assert!(err.to_string().contains("no violation was found"), "{err}");
    }

    /// The teardown decision, over every combination.
    #[test]
    fn the_teardown_kills_unless_the_page_never_navigated_or_was_quiesced_and_nothing_is_uninert() {
        for (uninert, navigated, quiesced, kill) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, true),
            (false, true, true, false),
            (true, false, false, true),
            (true, false, true, true),
            (true, true, false, true),
            (true, true, true, true),
        ] {
            let layers = Layers::new();
            if uninert {
                layers.note_uninert("w");
            }
            if quiesced {
                layers.set_quiesced();
            }
            assert_eq!(
                must_kill(&layers, navigated),
                kill,
                "uninert {uninert} navigated {navigated} quiesced {quiesced}"
            );
        }
    }
}
