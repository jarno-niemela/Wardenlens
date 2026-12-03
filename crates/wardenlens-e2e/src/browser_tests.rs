//! Unit tests of `browser`.

use super::*;
use crate::targets::auto_attach_params;
use serde_json::Value;

// ---- a fake CDP peer ----

use crate::cdp::{MAX_FRAME, read_frame};
use crate::discover::ChromeVersion;
use std::io::{BufReader, Write};
use std::sync::Mutex;

/// A peer that answers each command with what `responder` returns (replies and events, in order).
fn fake_peer(
    responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static,
) -> (Cdp, std::thread::JoinHandle<()>) {
    fake_peer_with(Arc::new(Diagnostics::new()), responder)
}

fn fake_peer_with(
    diag: Arc<Diagnostics>,
    mut responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static,
) -> (Cdp, std::thread::JoinHandle<()>) {
    let (client_reader, mut peer_writer) = std::io::pipe().unwrap();
    let (peer_reader, client_writer) = std::io::pipe().unwrap();
    let config = Config {
        exit_grace: Duration::ZERO,
        ..Config::default()
    };
    let (cdp, _threads) =
        Cdp::start(client_reader, client_writer, diag, config, Box::new(|| {})).unwrap();
    let peer = std::thread::spawn(move || {
        let mut reader = BufReader::new(peer_reader);
        while let Ok(Some(frame)) = read_frame(&mut reader, MAX_FRAME) {
            let cmd: Value = serde_json::from_slice(&frame).unwrap();
            for reply in responder(&cmd) {
                let mut bytes = reply.to_string().into_bytes();
                bytes.push(0);
                if peer_writer.write_all(&bytes).is_err() {
                    return;
                }
            }
        }
    });
    (cdp, peer)
}

fn done(cdp: &Cdp, peer: std::thread::JoinHandle<()>) {
    cdp.shutdown(); // releases the writer thread, so the peer reads EOF and ends
    peer.join().unwrap();
}

fn ok(cmd: &Value, result: &Value) -> Value {
    json!({"id": cmd["id"], "result": result})
}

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

fn attach_event(session: Option<&str>, target: &str, kind: &str, url: &str) -> Value {
    let mut params = json!({"targetInfo": {"targetId": target, "type": kind, "url": url}, "waitingForDebugger": false});
    if let Some(s) = session {
        params["sessionId"] = json!(s);
    }
    json!({"method": "Target.attachedToTarget", "params": params})
}

#[tokio::test]
async fn adoption_sets_auto_attach_once_and_never_creates_or_attaches_a_target() {
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let s = seen.clone();
    let (cdp, peer) = fake_peer(move |cmd| {
        s.lock().unwrap().push((
            cmd["method"].as_str().unwrap().to_owned(),
            cmd["params"].clone(),
        ));
        vec![
            ok(cmd, &json!({})),
            attach_event(Some("S1"), "P", "page", "about:blank"),
        ]
    });
    let session = adopt(&cdp, "P", Duration::from_secs(30)).await.unwrap();
    assert_eq!(session.id(), "S1");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        [("Target.setAutoAttach".to_owned(), auto_attach_params())]
    );
    done(&cdp, peer);
}

#[tokio::test]
async fn adoption_fails_closed_when_another_target_is_attached() {
    let (cdp, peer) = fake_peer(|cmd| {
        vec![
            ok(cmd, &json!({})),
            attach_event(
                Some("S0"),
                "U",
                "browser_ui",
                "chrome://omnibox-popup.top-chrome/",
            ),
            attach_event(Some("S1"), "P", "page", "about:blank"),
        ]
    });
    let err = adopt(&cdp, "P", Duration::from_secs(30)).await.unwrap_err();
    assert!(
        matches!(&err, Error::UnexpectedTarget { kind, url } if kind == "browser_ui" && url.starts_with("chrome://")),
        "{err}"
    );
    done(&cdp, peer);
}

#[tokio::test]
async fn adoption_refuses_an_attach_event_without_a_session_id() {
    let (cdp, peer) = fake_peer(|cmd| {
        vec![
            ok(cmd, &json!({})),
            attach_event(None, "P", "page", "about:blank"),
        ]
    });
    let err = adopt(&cdp, "P", Duration::from_secs(30)).await.unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "{err}");
    done(&cdp, peer);
}

#[tokio::test]
async fn adoption_times_out_naming_the_missing_event_when_the_page_is_never_attached() {
    let (cdp, peer) = fake_peer(|cmd| vec![ok(cmd, &json!({}))]);
    let err = adopt(&cdp, "P", Duration::from_millis(150))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::CommandTimeout { method, .. } if method == "Target.attachedToTarget"),
        "{err}"
    );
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

/// A started stand-in (no protocol bring-up), with a short teardown guard.
fn started(tmp: &Path, chrome: &Path, guard: Duration) -> Browser {
    let dir = BrowserDir::create(tmp).unwrap();
    let mut b = Browser::start(install(chrome), dir, &env_for(tmp, chrome)).unwrap();
    b.guard = guard;
    b
}

#[tokio::test]
async fn a_missing_chrome_variable_fails_naming_it_and_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let env = env_for(tmp.path(), Path::new("/nonexistent/chrome"));
    let err = Browser::launch_with_env(env).await.unwrap_err();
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
    let err = Browser::launch_with_env(env_for(tmp.path(), &chrome))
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
    let err = Browser::launch_with_env(env_for(tmp.path(), &chrome))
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
    let mut b = started(tmp.path(), &chrome, Duration::from_millis(500));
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
/bin/sh -c 'read x < "$0"' "$TMPDIR/f" </dev/null >/dev/null 2>&1 &
head -c 1 <&3 >/dev/null"#,
    );
    let b = started(tmp.path(), &chrome, Duration::from_secs(1));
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
    diag.push_line("fatal: late line".to_owned());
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
    let mut b = started(tmp.path(), &chrome, Duration::from_millis(500));
    b.launch_guard = Duration::from_millis(300);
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
    let failure = stop_child(rx, || kills.set(kills.get() + 1), Duration::from_secs(5)).await;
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
        Duration::from_secs(5),
    )
    .await;
    assert!(failure.is_none());
    assert_eq!(kills.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_child_that_survives_the_kill_is_an_exit_timeout_after_exactly_two_guards() {
    let (_tx, rx) = exit_channel();
    let started = tokio::time::Instant::now();
    let kills = std::cell::Cell::new(0);
    let failure = stop_child(rx, || kills.set(kills.get() + 1), Duration::from_secs(5)).await;
    assert!(
        matches!(failure, Some(Error::ExitTimeout { guard }) if guard == Duration::from_secs(5)),
        "{failure:?}"
    );
    assert_eq!(kills.get(), 1);
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(10),
        "one guard before the kill, one after"
    );
}
