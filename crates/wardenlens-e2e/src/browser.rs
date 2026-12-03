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
use crate::cdp::{Cdp, ClientThreads, Config, EXIT_GRACE};
use crate::diag::{Diagnostics, drain_stderr};
use crate::discover::{
    CHROME_VARIABLE, ChromeInstall, FIXED_LIST, SHELL, VERSION_GUARD, check_shell, choose, is_elf,
    run_version, version_env,
};
use crate::error::Error;
use crate::fixture::BrowserPermit;
use crate::launch::{Killer, Spawned, spawn_chrome};
use crate::layers::Layers;
use crate::layout::{
    BrowserDir, DIR_PREFIX, FALLBACK_BASE, RANDOM_LEN, choose_base, cleanup_stale_now,
};
use crate::procfs::{CMDLINE_CAP, read_cmdline_capped, wait_until_unnamed};
use crate::session::Session;
use crate::targets::{FIRST_PAGE_GUARD, adopt, wait_for_the_starting_page};

/// Launch to the first protocol answer.
pub(crate) const LAUNCH_GUARD: Duration = Duration::from_secs(8);
/// After the child exited, how long the waiter lets the stderr drain finish before it fails the commands.
pub(crate) const STDERR_GRACE: Duration = Duration::from_secs(1);
/// Each teardown wait is bounded by this unless a test says otherwise.
pub(crate) const TEARDOWN_GUARD: Duration = Duration::from_secs(5);

/// How long the end-of-test check waits for a refused target's session to answer its round trip.
const REFUSED_FENCE: Duration = Duration::from_secs(2);

/// The bounds of the waits of one browser. Production uses [`TEARDOWN_GUARD`] (5 s) for each teardown
/// bound, [`LAUNCH_GUARD`] for the launch, [`VERSION_GUARD`] for the `--version` run, [`STDERR_GRACE`]
/// for the waiter and [`EXIT_GRACE`] for the reader. A crate-internal test shortens only the bound whose
/// expiry is the behaviour under test and gives every other one a generous guard (TEST-5).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Guards {
    /// Step 1 of the teardown: the one budget Chrome gets, from sending `Browser.close`, to answer and
    /// exit before it is killed. [`request_close`] and [`stop_child`] share it (one deadline).
    pub(crate) close_grace: Duration,
    /// Step 2: how long the exit may take after the kill.
    pub(crate) kill_wait: Duration,
    /// Step 3: each thread join.
    pub(crate) join: Duration,
    /// Step 4: the `/proc` scan for processes naming the directory.
    pub(crate) scan: Duration,
    /// Launch to the first protocol answer.
    pub(crate) launch: Duration,
    /// The `--version` run, process exit.
    pub(crate) version: Duration,
    /// After the child exited, how long the waiter lets the stderr drain finish.
    pub(crate) stderr_grace: Duration,
    /// After the pipe ended, how long the reader waits for the exit status and the stderr tail.
    pub(crate) exit_grace: Duration,
}

impl Guards {
    /// The production bounds, except that the two waits that exist only so a failure message can name
    /// the exit status and hold the stderr tail are generous (30 s). A test that asserts on that text
    /// uses it (TEST-5): under load the production 1 s and 2 s graces could expire first and drop the
    /// text, and the assertion would then fail for a reason that has nothing to do with the code.
    pub(crate) fn settled() -> Self {
        Self {
            stderr_grace: Duration::from_secs(30),
            exit_grace: Duration::from_secs(30),
            ..Self::default()
        }
    }
}

impl Default for Guards {
    fn default() -> Self {
        Self {
            close_grace: TEARDOWN_GUARD,
            kill_wait: TEARDOWN_GUARD,
            join: TEARDOWN_GUARD,
            scan: TEARDOWN_GUARD,
            launch: LAUNCH_GUARD,
            version: VERSION_GUARD,
            stderr_grace: STDERR_GRACE,
            exit_grace: EXIT_GRACE,
        }
    }
}

/// The variables whose value is passed on as text: a set but non-UTF-8 value cannot be, and must never
/// be silently treated as unset (`WARDENLENS_CHROME` unset means "use the fixed list").
const TEXT_VARIABLES: [&str; 2] = [CHROME_VARIABLE, "PATH"];

/// Builds the environment map from OS strings. Entries whose name or value is not UTF-8 are skipped,
/// except the [`TEXT_VARIABLES`], which fail.
///
/// # Errors
///
/// [`Error::ChromeVariable`] for a non-UTF-8 `WARDENLENS_CHROME`; [`Error::NonUtf8Variable`] for `PATH`.
pub(crate) fn env_from_os(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Result<BTreeMap<String, String>, Error> {
    let mut map = BTreeMap::new();
    for (key, value) in vars {
        let Some(name) = key.to_str().map(str::to_owned) else {
            continue;
        };
        match value.into_string() {
            Ok(v) => {
                map.insert(name, v);
            }
            Err(raw) => match TEXT_VARIABLES.iter().find(|t| **t == name) {
                Some(&CHROME_VARIABLE) => {
                    return Err(Error::ChromeVariable {
                        value: raw.to_string_lossy().into_owned(),
                        problem: crate::error::FileProblem::NotUtf8,
                    });
                }
                Some(other) => return Err(Error::NonUtf8Variable { name: other }),
                None => {}
            },
        }
    }
    Ok(map)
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
    /// The adopted page; until [`Browser::launch`] has adopted it, a placeholder with an empty id that
    /// no caller can see.
    page: Session,
    layers: Layers,
    /// The browser permit, dropped once the teardown has returned.
    permit: Option<BrowserPermit>,
    torn_down: bool,
    guards: Guards,
}

#[derive(Debug)]
struct Threads {
    client: ClientThreads,
    stderr: JoinHandle<()>,
    waiter: JoinHandle<()>,
}

impl Browser {
    /// Finds, validates and starts Chrome (ADR 0011 section 2), checks its command line, and adopts the
    /// starting `about:blank` page and **every layer on it** (the handlers of ADR 0011 section 3 item 7
    /// are installed and the page's session has the layers before this returns; navigate only then).
    ///
    /// The `permit` is the process-wide cap of [`E2E_BROWSERS`](crate::E2E_BROWSERS) Chromes, taken by
    /// value so that the cap is enforced by the type: the browser holds it until
    /// [`Browser::teardown`] has returned (Chrome killed, waited for, its directory deleted), and a failed
    /// launch gives it back after cleaning up. The per-test hang guard is meant to start when the permit
    /// is taken, not when the test was queued: take it first, then start the guard.
    ///
    /// # Errors
    ///
    /// Every failure names its cause; see [`Error`]. After a failure the Chrome that was started is killed
    /// and its directory removed.
    pub async fn launch(permit: BrowserPermit) -> Result<Self, Error> {
        Self::launch_with_env(permit, env_from_os(std::env::vars_os())?).await
    }

    /// [`Browser::launch`] with an explicit environment instead of the process's: `WARDENLENS_CHROME`,
    /// `PATH` and `TMPDIR` are read from it, and `PATH` is the only one passed on to Chrome.
    ///
    /// # Errors
    ///
    /// See [`Browser::launch`].
    pub async fn launch_with_env(
        permit: BrowserPermit,
        parent_env: BTreeMap<String, String>,
    ) -> Result<Self, Error> {
        Self::launch_inner(parent_env, Guards::default())
            .await
            .map(|b| b.holding(permit))
    }

    /// [`Browser::launch_with_env`] with the state of the layers the caller made: the ICE ports of the
    /// test's [`World`](crate::World) are in it, so the wrapper of the adopted page allows them.
    ///
    /// # Errors
    ///
    /// See [`Browser::launch`].
    pub async fn launch_with_layers_and_env(
        permit: BrowserPermit,
        parent_env: BTreeMap<String, String>,
        layers: Layers,
    ) -> Result<Self, Error> {
        Self::launch_with_layers(parent_env, Guards::default(), layers)
            .await
            .map(|b| b.holding(permit))
    }

    /// [`Browser::launch_with_env`] for a **test of a failure message**: the waits that let the message
    /// name the child's exit status and hold its stderr tail are generous (30 s) instead of the
    /// production 1 s and 2 s (TEST-5: an assertion on that text must not depend on the load of the
    /// host). Everything else is as in [`Browser::launch_with_env`]. Not part of the supported API.
    ///
    /// # Errors
    ///
    /// See [`Browser::launch`].
    #[doc(hidden)]
    pub async fn launch_with_env_settled(
        permit: BrowserPermit,
        parent_env: BTreeMap<String, String>,
    ) -> Result<Self, Error> {
        Self::launch_inner(parent_env, Guards::settled())
            .await
            .map(|b| b.holding(permit))
    }

    fn holding(mut self, permit: BrowserPermit) -> Self {
        self.permit = Some(permit);
        self
    }

    /// [`Browser::launch_with_env`] with explicit bounds, so a crate-internal test can keep every
    /// success-path wait generous.
    pub(crate) async fn launch_inner(
        parent_env: BTreeMap<String, String>,
        guards: Guards,
    ) -> Result<Self, Error> {
        Self::launch_with_layers(parent_env, guards, Layers::new()).await
    }

    /// [`Browser::launch_inner`] with the state of the layers the caller made (the ICE ports of a
    /// [`World`](crate::World) are in it).
    pub(crate) async fn launch_with_layers(
        parent_env: BTreeMap<String, String>,
        guards: Guards,
        layers: Layers,
    ) -> Result<Self, Error> {
        let env = parent_env.clone();
        let (install, dir) = tokio::task::spawn_blocking(move || prepare(&env, guards))
            .await
            .map_err(|e| Error::PrepareTask(e.to_string()))??;
        let mut browser = Self::start(install, dir, &parent_env, guards)?;
        browser.layers = layers;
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
        guards: Guards,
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
        let on_fatal = kill_on_fatal(&killer);
        let (cdp, client) = match Cdp::start(
            stdout,
            stdin,
            diag.clone(),
            Config {
                exit_grace: guards.exit_grace,
                ..Config::default()
            },
            on_fatal,
        ) {
            Ok(p) => p,
            Err(e) => {
                abandon(&killer, &dir);
                let _reap = child.wait();
                return Err(e);
            }
        };
        let stderr_diag = diag.clone();
        let stderr_thread = match spawn_thread("chrome-stderr", move || {
            drain_stderr(stderr, &stderr_diag);
        }) {
            Ok(t) => t,
            Err(e) => {
                abandon(&killer, &dir);
                let _reap = child.wait();
                return Err(e);
            }
        };
        let waiter_diag = diag.clone();
        let waiter_cdp = cdp.clone();
        let waiter = match spawn_thread("chrome-waiter", move || {
            let status = match child.wait() {
                Ok(s) => s.to_string(),
                Err(e) => format!("wait failed: {e}"),
            };
            on_child_exit(status, &waiter_diag, &waiter_cdp, guards.stderr_grace);
        }) {
            Ok(t) => t,
            Err(e) => {
                // The child moved into the closure that could not run; it is killed, and left as a
                // zombie until this process ends.
                abandon(&killer, &dir);
                return Err(e);
            }
        };
        Ok(Self {
            page: Session::new(cdp.clone(), String::new()),
            layers: Layers::new(),
            permit: None,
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
            torn_down: false,
            guards,
        })
    }

    /// First answer, runtime command-line check, adoption of the starting page.
    async fn bring_up(&mut self) -> Result<(), Error> {
        match tokio::time::timeout(
            self.guards.launch,
            self.cdp.send(None, "Browser.getVersion", json!({})),
        )
        .await
        {
            Ok(answer) => {
                answer?;
            }
            Err(_elapsed) => {
                return Err(Error::LaunchTimeout {
                    guard: self.guards.launch,
                    detail: self.diag.describe(),
                });
            }
        }
        self.check_command_line()?;
        let target_id = wait_for_the_starting_page(&self.cdp, FIRST_PAGE_GUARD).await?;
        // The layers are enabled on the page's session by the handlers (`Page.enable` among them: page
        // events, `Page.windowOpen` included, only flow once it is on, section 3 item 7 (c)).
        let page = adopt(
            &self.cdp,
            &self.layers,
            &target_id,
            crate::cdp::COMMAND_TIMEOUT,
        )
        .await?;
        self.page = page;
        Ok(())
    }

    /// Reads `/proc/<pid>/cmdline` of the Chrome pid and requires `argv[1..]` to equal the committed list
    /// (and, when the validated file is the real ELF binary, `/proc/<pid>/exe` to be that file). Any
    /// failure kills Chrome: what cannot be verified is not allowed to run.
    ///
    /// Residual (ADR 0011 section 2): when the validated file is a wrapper script, `exe` is the
    /// interpreter, not Chrome, so only the command line is checked; and a wrapper that forks instead of
    /// `exec`ing shows its own command line and fails the check, which is the safe direction. A forking
    /// ELF wrapper whose own command line equals the list cannot be told from Chrome here.
    fn check_command_line(&self) -> Result<(), Error> {
        self.check_command_line_with(CMDLINE_CAP)
    }

    fn check_command_line_with(&self, cap: u64) -> Result<(), Error> {
        let pid = self.pid;
        let outcome = read_cmdline_capped(pid, cap)
            .map_err(|source| Error::ProcRead { pid, source })
            .and_then(|raw| {
                let expected = chrome_args(&self.dir.profile)?;
                verify_command_line(pid, &raw, cap, &expected)
            })
            .and_then(|()| {
                check_exe(
                    expected_exe(&self.install),
                    std::fs::read_link(format!("/proc/{pid}/exe")),
                )
            });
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
    pub fn page(&self) -> Session {
        self.page.clone()
    }

    /// The state of the no-network layers (ADR 0011 section 3): name the test's origin port with
    /// [`Layers::allow_origin_port`] before navigating, and read or set expectations on the
    /// [`Report`](crate::Report). There is no way to turn a layer off.
    #[must_use]
    pub fn layers(&self) -> &Layers {
        &self.layers
    }

    /// The end-of-test check (ADR 0011 section 3). **It ends the page**: every page is first navigated to
    /// `about:blank` so that unload-time requests are intercepted (`quiesce_pages`); do not use the page
    /// afterwards. It then waits until everything Chrome has reported so far
    /// has been recorded, then fails if the page broke a no-network rule (blocked or disallowed
    /// requests, unexpected `WebSockets`, CSP violations, windows, targets, `WebRTC`) that no
    /// [`Report::expect`](crate::Report::expect) covers, or if an expected entry never came. Every
    /// entry is listed, not only the first.
    ///
    /// # Errors
    ///
    /// [`Error::Violations`]; a command error of the round trips that make the check complete.
    pub async fn check_layers(&self) -> Result<(), Error> {
        // Events are handled inline by the dispatcher, in the order Chrome sent them, so an answer that
        // arrives after the events of a target has them all recorded. One round trip on the browser
        // connection, one on the page (an event of the page's renderer reaches us before the answer of
        // a command that travelled the same channel after it).
        let killer = self.killer.clone();
        let pid = self.pid;
        end_of_test(&self.cdp, &self.page, &self.layers, move || {
            if let Err(e) = killer.kill() {
                report(&format!("kill of pid {pid} failed: {e}"));
            }
        })
        .await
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

    /// Stops Chrome and removes its directory. **A browser whose page navigated is killed, not closed,
    /// unless [`Browser::check_layers`] ended its pages first** (it does so, or kills hard when a refused
    /// target could not be held inert): `Browser.close` runs unload handlers and detaches sessions, which
    /// lets paused requests and workers go. Page tests therefore end with `Fixture::finish`, never with a
    /// bare `teardown`. For a browser that did not navigate the order is, as in ADR 0011 section 2: `Browser.close` with
    /// one `Guards::close_grace` (5 s) for Chrome to answer and exit, kill if it is still there and wait
    /// up to `Guards::kill_wait`, close the pipe ends and join the threads (each bounded by
    /// `Guards::join`), scan `/proc` for processes of ours naming the directory (`Guards::scan`), remove
    /// the directory and check that it is gone (once more if it is back).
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
                self.guards.join
            ));
        }
        // The cap is given back only now: Chrome is gone and its directory deleted.
        drop(self.permit.take());
        first.map_or(Ok(()), Err)
    }

    /// The teardown steps. Returns the first failure and the names of the threads that outlived their
    /// guard (they are detached, not an error: the ADR leaves them to die with the process).
    async fn run_teardown(&mut self) -> (Option<Error>, Vec<&'static str>) {
        let mut first: Option<Error> = None;
        let mut stuck = Vec::new();

        // (1) and (2) Browser.close, then wait for the exit; both share ONE `close_grace` budget, and a
        // kill follows if Chrome is still there. The answer of Browser.close does not matter: Chrome may
        // close the pipe before it answers.
        let pid = self.pid;
        let killer = self.killer.clone();
        let kill = move || {
            if let Err(e) = killer.kill() {
                report(&format!("kill of pid {pid} failed: {e}"));
            }
        };
        // `Browser.close` runs the page's unload handlers and detaches the sessions, which lets a request
        // Fetch holds go (M36) and a paused worker run (M40). So a browser whose page navigated and whose
        // pages were not quiesced by `check_layers`, or that has a target that could not be held inert, is
        // **killed**, not closed. (Page tests end with `Fixture::finish`, which does the check first.)
        let hard = must_kill(&self.layers, self.page.has_navigated());
        let stopped = if hard {
            stop_child(
                self.diag.exit_watch(),
                kill,
                Duration::ZERO,
                self.guards.kill_wait,
            )
            .await
        } else {
            close_and_stop(
                &self.cdp,
                self.diag.exit_watch(),
                kill,
                self.guards.close_grace,
                self.guards.kill_wait,
            )
            .await
        };
        if let Some(e) = stopped {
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
                if !join_bounded(handle, self.guards.join).await {
                    stuck.push(name);
                }
            }
        }

        // (4) and (5) scan, remove, check; repeat once if the directory is back.
        let scan_guard = self.guards.scan;
        let dir_path = self.dir.dir.clone();
        let survivors_seen = clear_dir(&self.dir, || {
            let dir_path = dir_path.clone();
            async move { wait_until_unnamed(&dir_path, scan_guard, POLL).await }
        })
        .await;
        if !survivors_seen.is_empty() {
            first.get_or_insert(Error::ProcessesRemain {
                dir: self.dir.dir.clone(),
                pids: survivors_seen,
                guard: self.guards.scan,
            });
        }
        if self.dir.dir.exists() {
            first.get_or_insert(Error::DirRemains {
                dir: self.dir.dir.clone(),
                detail: "removal did not make it disappear (a process recreated it, or it is not removable)"
                    .to_owned(),
            });
        }
        // (6) the process-wide browser permit of ADR 0011 section 4 (`E2E_BROWSERS`) is held by the caller
        // (`Fixture`) and dropped only after this teardown has returned.
        self.torn_down = true;
        (first, stuck)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Best effort and nothing else: kill without waiting, never block, never panic. After a completed
        // teardown the kill finds nothing (the pidfd names the reaped process); after an incomplete one it
        // is the safe thing to do. The directory is left to the next run's start-up cleanup.
        let _result = self.killer.kill();
        if self.torn_down {
            return;
        }
        report(&format!(
            "Browser dropped without teardown().await; pid {} killed, {} left for the next run's cleanup",
            self.pid,
            self.dir.dir.display()
        ));
    }
}

/// Whether the teardown must kill Chrome instead of sending `Browser.close`: a refused target could not be
/// held inert, or the page navigated and the end-of-test check did not end its pages.
fn must_kill(layers: &Layers, page_navigated: bool) -> bool {
    !layers.uninert().is_empty() || (page_navigated && !layers.is_quiesced())
}

/// The end-of-test sequence of [`Browser::check_layers`], with the kill as a parameter.
///
/// - A refused target that could not be held inert (`Layers::uninert`): **no navigation**, which would let it
///   run (M40). The round trips run on what is already recorded, then `kill` ends Chrome hard, then the
///   check's verdict is returned.
/// - Otherwise the pages are ended (`quiesce_pages`). If that fails the check still runs and both are
///   returned ([`Error::Quiesce`]), and the pages stay not-quiesced, so the teardown kills.
/// - Otherwise the pages are marked quiesced and the check runs.
async fn end_of_test(
    cdp: &Cdp,
    page: &Session,
    layers: &Layers,
    kill: impl FnOnce(),
) -> Result<(), Error> {
    if !layers.uninert().is_empty() {
        let fenced = fence_and_check(cdp, page, layers).await;
        kill();
        return fenced;
    }
    if let Err(e) = quiesce_pages(page, cdp, layers).await {
        let found = match fence_and_check(cdp, page, layers).await {
            Ok(()) => "no violation was found".to_owned(),
            Err(found) => found.to_string(),
        };
        return Err(Error::Quiesce {
            cause: e.to_string(),
            layers: found,
        });
    }
    layers.set_quiesced();
    fence_and_check(cdp, page, layers).await
}

/// Ends every page's life **while interception still answers**: the adopted page and each refused popup are
/// navigated to `about:blank` (the adopted one waits for the load), so a `visibilitychange`, `pagehide` or
/// `unload` handler runs now, its `fetch(..., {keepalive: true})` or beacon is paused by `Fetch` and failed
/// (and recorded), instead of being sent by Chrome after the sessions are gone at `Browser.close` (measured:
/// a keepalive fetch fired during the close reached another loopback port in 4 of 4 runs, ADR 0011 M36). A
/// page of `about:blank` has no handlers, so the close that follows runs none.
///
/// # Errors
///
/// The error of the adopted page's navigation (the connection is gone, or it never loaded).
async fn quiesce_pages(page: &Session, cdp: &Cdp, layers: &Layers) -> Result<(), Error> {
    for session in layers.refused_sessions() {
        // Best effort, like the round trip of a refused session: the popup may be gone or paused.
        let _answer = cdp
            .send_with_timeout(
                Some(&session),
                "Page.navigate",
                json!({ "url": "about:blank" }),
                REFUSED_FENCE,
            )
            .await;
    }
    page.navigate("about:blank").await
}

/// The body of [`Browser::check_layers`]: one round trip on the browser connection and one on the page, so
/// that every event Chrome sent before them has been handled, **then** the check of the log.
///
/// The refused pages (popups) are round-tripped too, each on its own session, best effort: a popup that is
/// already gone cannot answer, and its events were delivered before it went. **The limit:** an event of a
/// target that is neither the adopted page nor a refused session (a worker, say) is covered by the
/// browser-connection round trip only; Chrome does not order events across processes.
async fn fence_and_check(cdp: &Cdp, page: &Session, layers: &Layers) -> Result<(), Error> {
    fence_and_check_with(cdp, page, layers, REFUSED_FENCE).await
}

/// [`fence_and_check`] with the bound of the refused sessions' round trips as a parameter.
async fn fence_and_check_with(
    cdp: &Cdp,
    page: &Session,
    layers: &Layers,
    refused_fence: Duration,
) -> Result<(), Error> {
    cdp.send(None, "Browser.getVersion", json!({})).await?;
    page.evaluate("0").await?;
    for session in layers.refused_sessions() {
        // The target may be gone: a closed popup has nothing more to say.
        // A prerender or a paused popup may never answer: the round trip is best effort and is cut at
        // `REFUSED_FENCE` (the expiry is the behaviour, not a failure).
        let _answer = cdp
            .send_with_timeout(
                Some(&session),
                "Runtime.evaluate",
                json!({ "expression": "0" }),
                refused_fence,
            )
            .await;
    }
    layers.report().check()
}

/// Asks Chrome to close, waiting at most `grace` for the answer. The answer does not matter: Chrome may
/// close the pipe before it answers, and the exit is watched separately.
async fn request_close(cdp: &Cdp, grace: Duration) {
    let _answer = tokio::time::timeout(grace, cdp.send(None, "Browser.close", json!({}))).await;
}

/// Teardown steps (1) and (2): `Browser.close` and the wait for the exit share ONE budget of
/// `close_grace` counted from the moment the command is sent (a Chrome that neither answers nor exits is
/// killed after one close grace, not two); then `kill` and up to `kill_wait` for the exit.
async fn close_and_stop(
    cdp: &Cdp,
    exited: tokio::sync::watch::Receiver<bool>,
    kill: impl FnOnce(),
    close_grace: Duration,
    kill_wait: Duration,
) -> Option<Error> {
    close_and_stop_with(
        request_close(cdp, close_grace),
        exited,
        kill,
        close_grace,
        kill_wait,
    )
    .await
}

/// [`close_and_stop`] with the request as a future, so a test can answer at a set (virtual) time.
async fn close_and_stop_with(
    request: impl std::future::Future<Output = ()>,
    exited: tokio::sync::watch::Receiver<bool>,
    kill: impl FnOnce(),
    close_grace: Duration,
    kill_wait: Duration,
) -> Option<Error> {
    let deadline = tokio::time::Instant::now().checked_add(close_grace);
    request.await;
    let remaining = deadline.map_or(Duration::ZERO, |d| {
        d.saturating_duration_since(tokio::time::Instant::now())
    });
    stop_child(exited, kill, remaining, kill_wait).await
}

/// Teardown steps (1) and (2) after `Browser.close` was sent: give the exit `close_grace` to show on
/// `exited`; if it does not, `kill` and give it `kill_wait` (`Guards::close_grace` and
/// `Guards::kill_wait`). `None` when the child is gone,
/// [`Error::ExitTimeout`] when it is still there after the kill.
async fn stop_child(
    mut exited: tokio::sync::watch::Receiver<bool>,
    kill: impl FnOnce(),
    close_grace: Duration,
    kill_wait: Duration,
) -> Option<Error> {
    if tokio::time::timeout(close_grace, exited.wait_for(|e| *e))
        .await
        .is_ok()
    {
        return None;
    }
    kill();
    match tokio::time::timeout(kill_wait, exited.wait_for(|e| *e)).await {
        Ok(_) => None,
        Err(_elapsed) => Some(Error::ExitTimeout { guard: kill_wait }),
    }
}

/// Teardown steps (4) and (5): scan for processes naming the directory, remove it, check that it is gone,
/// and once more if it is back. Returns the survivors the last scan that found any saw.
async fn clear_dir<F, Fut>(dir: &BrowserDir, mut scan: F) -> Vec<u32>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<u32>>>,
{
    let mut survivors_seen = Vec::new();
    for _attempt in 0..2 {
        match scan().await {
            Ok(left) if left.is_empty() => {}
            Ok(left) => survivors_seen = left,
            Err(e) => report(&format!("cannot scan /proc: {e}")),
        }
        let removed = dir.remove();
        if !dir.dir.exists() {
            break;
        }
        if let Err(e) = removed {
            report(&format!("cannot remove {}: {e}", dir.dir.display()));
        }
    }
    survivors_seen
}

/// What the CDP client calls when the protocol went wrong and the browser must die: the browser is being
/// killed because of it, and if it is already gone there is nothing to kill.
fn kill_on_fatal(killer: &Arc<Killer>) -> Box<dyn Fn() + Send + Sync> {
    let killer = killer.clone();
    Box::new(move || {
        let _result = killer.kill();
    })
}

/// A start that failed half way: kill the child and remove the directory.
fn abandon(killer: &Killer, dir: &BrowserDir) {
    // The child may already be gone.
    let _killed = killer.kill();
    if let Err(e) = dir.remove() {
        report(&format!("cannot remove {}: {e}", dir.dir.display()));
    }
}

/// Starts a named harness thread.
fn spawn_thread(
    name: &'static str,
    f: impl FnOnce() + Send + 'static,
) -> Result<JoinHandle<()>, Error> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(f)
        .map_err(|source| Error::Thread { name, source })
}

/// The pure part of the command-line check: the raw bytes must be shorter than `cap` (a longer one was
/// cut off and cannot be compared) and `argv[1..]` must equal `expected`.
fn verify_command_line(pid: u32, raw: &[u8], cap: u64, expected: &[String]) -> Result<(), Error> {
    if u64::try_from(raw.len()).is_ok_and(|n| n >= cap) {
        return Err(Error::CmdlineTooLong { pid, cap });
    }
    compare_cmdline(raw, expected)
}

/// The file `/proc/<pid>/exe` must name: the validated path when it is the real ELF binary, `None` for
/// a wrapper script (its `exe` is the interpreter).
fn expected_exe(install: &ChromeInstall) -> Option<&Path> {
    is_elf(&install.path).then_some(install.path.as_path())
}

/// When the validated file is the real binary (`expected` is `Some`), `/proc/<pid>/exe` must name it.
fn check_exe(
    expected: Option<&Path>,
    actual: std::io::Result<std::path::PathBuf>,
) -> Result<(), Error> {
    let Some(expected) = expected else {
        return Ok(());
    };
    match actual {
        Ok(a) if a == expected => Ok(()),
        Ok(a) => Err(Error::ExeMismatch {
            expected: expected.to_path_buf(),
            // `/proc/<pid>/exe` names whatever file the process runs: untrusted text in a message.
            found: crate::error::escape_controls(&a.display().to_string()),
        }),
        Err(e) => Err(Error::ExeMismatch {
            expected: expected.to_path_buf(),
            found: crate::error::escape_controls(&format!("unreadable: {e}")),
        }),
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
fn prepare(
    env: &BTreeMap<String, String>,
    guards: Guards,
) -> Result<(ChromeInstall, BrowserDir), Error> {
    static CLEANUP: Once = Once::new();
    prepare_with(env, guards, Path::new(FALLBACK_BASE), |base| {
        CLEANUP.call_once(|| {
            let removed = cleanup_stale_now(base);
            if !removed.is_empty() {
                report(&format!(
                    "removed {} stale directories of dead harnesses from {}",
                    removed.len(),
                    base.display()
                ));
            }
        });
    })
}

/// [`prepare`] with the start-up cleanup and the base used when the map has no `TMPDIR` as parameters
/// (the cleanup is called with the base directory after this harness's own `harness.pid` exists, so it
/// never judges its own directory; the fallback is [`FALLBACK_BASE`] in production and a distinct
/// directory in a test, so that a regression to the process's own temp dir is visible).
fn prepare_with(
    env: &BTreeMap<String, String>,
    guards: Guards,
    fallback: &Path,
    cleanup: impl FnOnce(&Path),
) -> Result<(ChromeInstall, BrowserDir), Error> {
    let variable = env.get(CHROME_VARIABLE).map(String::as_str);
    let path = choose(variable, &FIXED_LIST)?;
    // Hermetic: the map decides, never the process's own temp dir.
    let temp_dir = env
        .get("TMPDIR")
        .map_or_else(|| fallback.to_path_buf(), std::path::PathBuf::from);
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
    let version = run_version(&path, &version_env(env, ver_dir.path()), guards.version)?;
    drop(ver_dir);

    let dir = BrowserDir::create(&base)?;
    cleanup(&base);
    Ok((ChromeInstall { path, version }, dir))
}

#[cfg(test)]
#[path = "browser_tests.rs"]
mod tests;
