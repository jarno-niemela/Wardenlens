//! One headless Chrome: launch, the runtime command-line check, adoption of the starting page, and the
//! explicit teardown (ADR 0011 section 2 and section 3 item 7).

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Once};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::json;

use crate::POLL;
use crate::args::{chrome_args, compare_cmdline};
use crate::cdp::{Cdp, ClientThreads, Config};
use crate::diag::{Diagnostics, drain_stderr};
use crate::discover::{
    CHROME_VARIABLE, ChromeInstall, FIXED_LIST, SHELL, VERSION_GUARD, check_shell, choose,
    run_version, version_env,
};
use crate::error::Error;
use crate::launch::{Killer, Spawned, spawn_chrome};
use crate::layout::{BrowserDir, DIR_PREFIX, RANDOM_LEN, choose_base, cleanup_stale_now};
use crate::procfs::{CMDLINE_CAP, read_cmdline, wait_until_unnamed};
use crate::session::Session;
use crate::targets::{FIRST_PAGE_GUARD, adopt, wait_for_the_starting_page};

/// Launch to the first protocol answer.
pub(crate) const LAUNCH_GUARD: Duration = Duration::from_secs(8);
/// After the child exited, how long the waiter lets the stderr drain finish before it fails the commands.
pub(crate) const STDERR_GRACE: Duration = Duration::from_secs(1);
/// `Browser.close`, each thread join, the exit wait and the `/proc` scan are each bounded by this.
pub(crate) const TEARDOWN_GUARD: Duration = Duration::from_secs(5);

/// The process environment as a map; names or values that are not UTF-8 are skipped.
fn process_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// A running Chrome. Every test ends with [`Browser::teardown`]; `Drop` only kills and says so.
#[derive(Debug)]
pub struct Browser {
    cdp: Cdp,
    killer: Arc<Killer>,
    dir: BrowserDir,
    diag: Arc<Diagnostics>,
    threads: Option<Threads>,
    install: ChromeInstall,
    pid: u32,
    page: Option<Session>,
    torn_down: bool,
    /// The bound of each teardown wait; [`TEARDOWN_GUARD`] outside tests.
    guard: Duration,
    /// The bound of the wait for the first protocol answer; [`LAUNCH_GUARD`] outside tests.
    launch_guard: Duration,
}

#[derive(Debug)]
struct Threads {
    client: ClientThreads,
    stderr: JoinHandle<()>,
    waiter: JoinHandle<()>,
}

impl Browser {
    /// Finds, validates and starts Chrome (ADR 0011 section 2), checks its command line, and adopts the
    /// starting `about:blank` page.
    ///
    /// # Errors
    ///
    /// Every failure names its cause; see [`Error`]. After a failure the Chrome that was started is killed
    /// and its directory removed.
    pub async fn launch() -> Result<Self, Error> {
        Self::launch_with_env(process_env()).await
    }

    /// [`Browser::launch`] with an explicit environment instead of the process's: `WARDENLENS_CHROME`,
    /// `PATH` and `TMPDIR` are read from it, and `PATH` is the only one passed on to Chrome.
    ///
    /// # Errors
    ///
    /// See [`Browser::launch`].
    pub async fn launch_with_env(parent_env: BTreeMap<String, String>) -> Result<Self, Error> {
        let env = parent_env.clone();
        let (install, dir) = tokio::task::spawn_blocking(move || prepare(&env))
            .await
            .map_err(|e| Error::Protocol(format!("the preparation task failed: {e}")))??;
        let mut browser = Self::start(install, dir, &parent_env)?;
        match browser.bring_up().await {
            Ok(()) => Ok(browser),
            Err(e) => {
                if let Err(secondary) = browser.teardown().await {
                    report(&format!(
                        "teardown after a failed launch also failed: {secondary}"
                    ));
                }
                Err(e)
            }
        }
    }

    fn start(
        install: ChromeInstall,
        dir: BrowserDir,
        parent_env: &BTreeMap<String, String>,
    ) -> Result<Self, Error> {
        let Spawned {
            mut child,
            stdin,
            stdout,
            stderr,
            killer,
        } = match spawn_chrome(&install.path, &dir, parent_env) {
            Ok(s) => s,
            Err(e) => {
                // Nothing runs: only the directory is left to remove.
                if let Err(r) = dir.remove() {
                    report(&format!("cannot remove {}: {r}", dir.dir.display()));
                }
                return Err(e);
            }
        };
        let pid = child.id();
        let diag = Arc::new(Diagnostics::new());
        let on_fatal = {
            let killer = killer.clone();
            Box::new(move || {
                // The browser is being killed because the protocol went wrong; if it is already gone
                // there is nothing to kill.
                let _result = killer.kill();
            })
        };
        let (cdp, client) =
            match Cdp::start(stdout, stdin, diag.clone(), Config::default(), on_fatal) {
                Ok(p) => p,
                Err(e) => {
                    let _kill = killer.kill();
                    let _reap = child.wait();
                    if let Err(r) = dir.remove() {
                        report(&format!("cannot remove {}: {r}", dir.dir.display()));
                    }
                    return Err(e);
                }
            };
        let stderr_diag = diag.clone();
        let stderr_thread = std::thread::Builder::new()
            .name("chrome-stderr".to_owned())
            .spawn(move || drain_stderr(stderr, &stderr_diag))
            .map_err(|e| Error::Protocol(format!("cannot start the stderr thread: {e}")))?;
        let waiter_diag = diag.clone();
        let waiter_cdp = cdp.clone();
        let waiter = std::thread::Builder::new()
            .name("chrome-waiter".to_owned())
            .spawn(move || {
                let status = match child.wait() {
                    Ok(s) => s.to_string(),
                    Err(e) => format!("wait failed: {e}"),
                };
                on_child_exit(status, &waiter_diag, &waiter_cdp, STDERR_GRACE);
            })
            .map_err(|e| Error::Protocol(format!("cannot start the waiter thread: {e}")))?;
        Ok(Self {
            cdp,
            killer,
            dir,
            diag,
            threads: Some(Threads {
                client,
                stderr: stderr_thread,
                waiter,
            }),
            install,
            pid,
            page: None,
            torn_down: false,
            guard: TEARDOWN_GUARD,
            launch_guard: LAUNCH_GUARD,
        })
    }

    /// First answer, runtime command-line check, adoption of the starting page.
    async fn bring_up(&mut self) -> Result<(), Error> {
        match tokio::time::timeout(
            self.launch_guard,
            self.cdp.send(None, "Browser.getVersion", json!({})),
        )
        .await
        {
            Ok(answer) => {
                answer?;
            }
            Err(_elapsed) => {
                return Err(Error::LaunchTimeout {
                    guard: self.launch_guard,
                    detail: self.diag.describe(),
                });
            }
        }
        self.check_command_line()?;
        let target_id = wait_for_the_starting_page(&self.cdp, FIRST_PAGE_GUARD).await?;
        let page = adopt(&self.cdp, &target_id, crate::cdp::COMMAND_TIMEOUT).await?;
        // Page events (load, windowOpen) only flow once Page is enabled on the session (section 3 item 7 (c)).
        page.send("Page.enable", json!({})).await?;
        self.page = Some(page);
        Ok(())
    }

    /// Reads `/proc/<pid>/cmdline` of the Chrome pid and requires `argv[1..]` to equal the committed list.
    /// A mismatch kills Chrome.
    fn check_command_line(&self) -> Result<(), Error> {
        let pid = self.pid;
        let raw = read_cmdline(pid).map_err(|source| Error::ProcRead { pid, source })?;
        if u64::try_from(raw.len()).is_ok_and(|n| n >= CMDLINE_CAP) {
            return Err(Error::Protocol(format!(
                "/proc/{pid}/cmdline is longer than {CMDLINE_CAP} bytes"
            )));
        }
        let outcome =
            chrome_args(&self.dir.profile).and_then(|expected| compare_cmdline(&raw, &expected));
        if outcome.is_err() {
            // Detect and kill: a Chrome with another command line must not run.
            let _result = self.killer.kill();
        }
        outcome
    }
}

impl Browser {
    /// The adopted starting page, with its flat session. [`Browser::launch`] only returns once the page
    /// is adopted.
    #[must_use]
    pub fn page(&self) -> Option<Session> {
        self.page.clone()
    }

    /// The Chrome that was validated and launched.
    #[must_use]
    pub fn install(&self) -> &ChromeInstall {
        &self.install
    }

    /// The per-browser directory (`HOME`, `TMPDIR` and the profile live under it).
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir.dir
    }

    /// The process id of Chrome.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Stops Chrome and removes its directory, in the order of ADR 0011 section 2: `Browser.close` (5 s),
    /// kill if still there, wait for the child, close the pipe ends and join the threads (each bounded by
    /// 5 s), scan `/proc` until no process names the directory, remove the directory and check that it is
    /// gone (once more if it is back).
    ///
    /// Every step runs even when an earlier one failed; the first failure is returned.
    ///
    /// # Errors
    ///
    /// [`Error::ExitTimeout`], [`Error::ProcessesRemain`] or [`Error::DirRemains`], naming the path.
    pub async fn teardown(mut self) -> Result<(), Error> {
        let (first, stuck) = self.run_teardown().await;
        for name in stuck {
            report(&format!(
                "the {name} thread did not end within {:?}; it is left to die with the process",
                self.guard
            ));
        }
        first.map_or(Ok(()), Err)
    }

    /// The teardown steps. Returns the first failure and the names of the threads that outlived their
    /// guard (they are detached, not an error: the ADR leaves them to die with the process).
    async fn run_teardown(&mut self) -> (Option<Error>, Vec<&'static str>) {
        self.torn_down = true;
        let mut first: Option<Error> = None;
        let mut stuck = Vec::new();

        // (1) Browser.close, then give the exit 5 s; kill if Chrome is still there. The answer of
        // Browser.close does not matter: Chrome may close the pipe before it answers.
        let _answer =
            tokio::time::timeout(self.guard, self.cdp.send(None, "Browser.close", json!({}))).await;
        let pid = self.pid;
        let killer = self.killer.clone();
        let kill = move || {
            if let Err(e) = killer.kill() {
                report(&format!("kill of pid {pid} failed: {e}"));
            }
        };
        if let Some(e) = stop_child(self.diag.exit_watch(), kill, self.guard).await {
            first.get_or_insert(e);
        }

        // (3) close the harness's pipe ends and join the threads, each bounded.
        self.cdp.shutdown();
        if let Some(t) = self.threads.take() {
            for (name, handle) in [
                ("writer", t.client.writer),
                ("reader", t.client.reader),
                ("stderr drain", t.stderr),
                ("waiter", t.waiter),
            ] {
                if !join_bounded(handle, self.guard).await {
                    stuck.push(name);
                }
            }
        }

        // (4) and (5) scan, remove, check; repeat once if the directory is back.
        let mut survivors_seen = Vec::new();
        for _attempt in 0..2 {
            match wait_until_unnamed(&self.dir.dir, self.guard, POLL).await {
                Ok(left) if left.is_empty() => {}
                Ok(left) => survivors_seen = left,
                Err(e) => report(&format!("cannot scan /proc: {e}")),
            }
            let removed = self.dir.remove();
            if !self.dir.dir.exists() {
                break;
            }
            if let Err(e) = removed {
                report(&format!("cannot remove {}: {e}", self.dir.dir.display()));
            }
        }
        if !survivors_seen.is_empty() {
            first.get_or_insert(Error::ProcessesRemain {
                dir: self.dir.dir.clone(),
                pids: survivors_seen,
                guard: self.guard,
            });
        }
        if self.dir.dir.exists() {
            first.get_or_insert(Error::DirRemains {
                dir: self.dir.dir.clone(),
                detail: "removal did not make it disappear (a process recreated it, or it is not removable)"
                    .to_owned(),
            });
        }
        // (6) the process-wide permit of ADR 0011 section 4 is released here by the part that adds it.
        (first, stuck)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if self.torn_down {
            return;
        }
        // Best effort and nothing else: kill without waiting, never block, never panic. The directory is
        // left to the next run's start-up cleanup.
        let _result = self.killer.kill();
        report(&format!(
            "Browser dropped without teardown().await; pid {} killed, {} left for the next run's cleanup",
            self.pid,
            self.dir.dir.display()
        ));
    }
}

/// Teardown steps (1) and (2) after `Browser.close` was sent: give the exit `guard` to show on `exited`;
/// if it does not, `kill` and give it `guard` again. `None` when the child is gone, [`Error::ExitTimeout`]
/// when it is still there after the kill.
async fn stop_child(
    mut exited: tokio::sync::watch::Receiver<bool>,
    kill: impl FnOnce(),
    guard: Duration,
) -> Option<Error> {
    if tokio::time::timeout(guard, exited.wait_for(|e| *e))
        .await
        .is_ok()
    {
        return None;
    }
    kill();
    match tokio::time::timeout(guard, exited.wait_for(|e| *e)).await {
        Ok(_) => None,
        Err(_elapsed) => Some(Error::ExitTimeout { guard }),
    }
}

/// What the waiter thread does when the child is gone: record the status, let the stderr drain reach its
/// end (at most `grace`) so the failure message holds the whole tail, then fail the pending commands.
/// Returns whether the drain had finished.
fn on_child_exit(status: String, diag: &Diagnostics, cdp: &Cdp, grace: Duration) -> bool {
    diag.set_exit(status);
    let drained = diag.wait_stderr_done(grace);
    cdp.child_exited();
    drained
}

/// Waits for a thread to finish for at most `guard`, polling `is_finished` so no runtime thread blocks.
/// Returns whether it ended; a thread that outlives the guard is detached.
async fn join_bounded(handle: JoinHandle<()>, guard: Duration) -> bool {
    let finished = tokio::time::timeout(guard, async {
        while !handle.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok();
    if finished {
        // A panicked thread already printed its panic message; the join result carries nothing else.
        let _panicked = handle.join();
    }
    finished
}

#[expect(
    clippy::print_stderr,
    reason = "a dev-only test harness: the only channel to the developer where no error can be returned"
)]
fn report(message: &str) {
    eprintln!("wardenlens-e2e: {message}");
}

/// Everything before the spawn: pick and validate Chrome, check `/bin/sh`, create the browser directory,
/// run the once-per-process start-up cleanup.
fn prepare(env: &BTreeMap<String, String>) -> Result<(ChromeInstall, BrowserDir), Error> {
    static CLEANUP: Once = Once::new();
    let variable = env.get(CHROME_VARIABLE).map(String::as_str);
    let path = choose(variable, &FIXED_LIST)?;
    let temp_dir = env
        .get("TMPDIR")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let base = choose_base(&temp_dir);

    // The version run has its own throwaway directory and environment.
    let ver_dir = tempfile::Builder::new()
        .prefix(&format!("{DIR_PREFIX}ver-{}-", std::process::id()))
        .rand_bytes(RANDOM_LEN)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(&base)
        .map_err(|source| Error::Layout {
            what: "creating the version-run directory in",
            path: base.clone(),
            source,
        })?;
    check_shell(Path::new(SHELL))?;
    let version = run_version(&path, &version_env(env, ver_dir.path()), VERSION_GUARD)?;
    drop(ver_dir);

    let dir = BrowserDir::create(&base)?;
    // After this harness's own harness.pid exists, so it never judges its own directory.
    CLEANUP.call_once(|| {
        let removed = cleanup_stale_now(&base);
        if !removed.is_empty() {
            report(&format!(
                "removed {} stale directories of dead harnesses from {}",
                removed.len(),
                base.display()
            ));
        }
    });
    Ok((ChromeInstall { path, version }, dir))
}

#[cfg(test)]
#[path = "browser_tests.rs"]
mod tests;
