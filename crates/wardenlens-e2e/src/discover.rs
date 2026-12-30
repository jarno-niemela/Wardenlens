//! Finding and validating Chrome (ADR 0011 section 2): `WARDENLENS_CHROME` alone when set, else the fixed
//! list with the real binary preferred over the wrapper script; then the version run and the `/bin/sh`
//! check. Every failure names the variable, the path or the list, and the observed cause (ERR-6); nothing
//! here skips silently.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::args::version_args;
use crate::error::{Error, FileProblem, VersionProblem};

/// The variable that names the Chrome to use.
pub const CHROME_VARIABLE: &str = "WARDENLENS_CHROME";

/// The fixed list, in order, used only when [`CHROME_VARIABLE`] is unset.
pub(crate) const FIXED_LIST: [&str; 4] = [
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
];

/// The shell the pipe launch needs.
pub(crate) const SHELL: &str = "/bin/sh";

/// The `--version` hang guard. It only turns a hang into a clear error, so it is far above what a busy host needs: the
/// first start of Chrome reads about 250 MB, and with a load of 8 on 4 CPUs that took over 5 s (#898; 0.3 s when warm).
pub(crate) const VERSION_GUARD: Duration = Duration::from_secs(60);

/// The most `--version` output that is read (SEC-2).
const VERSION_OUTPUT_CAP: u64 = 4096;

/// A Chrome that passed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeInstall {
    /// The canonical absolute path that will be launched.
    pub path: PathBuf,
    /// What it reported.
    pub version: ChromeVersion,
}

/// The answer of `<chrome> --version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeVersion {
    /// The whole trimmed first line, for example `Google Chrome 158.0.8127.36`. This is the string the
    /// baseline sidecars are compared with (ADR 0011 section 6).
    pub full: String,
    /// The first dotted four-number group in it.
    pub numbers: [u32; 4],
}

/// Checks that `path` exists, is a regular file and has an execute bit; returns its canonical path.
///
/// # Errors
///
/// The [`FileProblem`] that was observed.
pub(crate) fn check_executable(path: &Path) -> Result<PathBuf, FileProblem> {
    let canonical = std::fs::canonicalize(path).map_err(FileProblem::Io)?;
    let meta = std::fs::metadata(&canonical).map_err(FileProblem::Io)?;
    if !meta.is_file() {
        return Err(FileProblem::NotRegularFile);
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o111 == 0 {
        return Err(FileProblem::NotExecutable { mode });
    }
    Ok(canonical)
}

/// Checks `/bin/sh` (or the path given, for tests).
///
/// # Errors
///
/// [`Error::ShellUnusable`] with the observed cause.
pub(crate) fn check_shell(shell: &Path) -> Result<(), Error> {
    check_executable(shell)
        .map(|_| ())
        .map_err(|problem| Error::ShellUnusable { problem })
}

fn read_prefix(path: &Path, n: u64) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    std::fs::File::open(path)?.take(n).read_to_end(&mut out)?;
    Ok(out)
}

/// Whether `path` starts with the ELF magic (the real binary, not a wrapper script).
pub(crate) fn is_elf(path: &Path) -> bool {
    read_prefix(path, 4).is_ok_and(|p| p == b"\x7fELF")
}

/// For a fixed-list entry: a wrapper script (`#!`) is swapped for a sibling file named `chrome` in the
/// same directory when that starts with the ELF magic; otherwise the wrapper stays.
fn prefer_real_binary(canonical: PathBuf) -> PathBuf {
    let is_script = read_prefix(&canonical, 2).is_ok_and(|p| p == b"#!");
    if !is_script {
        return canonical;
    }
    let Some(dir) = canonical.parent() else {
        return canonical;
    };
    let sibling = dir.join("chrome");
    let Ok(sibling_canonical) = check_executable(&sibling) else {
        return canonical;
    };
    if read_prefix(&sibling_canonical, 4).is_ok_and(|p| p == b"\x7fELF") {
        sibling_canonical
    } else {
        canonical
    }
}

/// Picks the Chrome path: `variable` alone when it is `Some` (exactly as given, canonicalised, no sibling
/// swap), else the first usable entry of `fixed` with the real binary preferred.
///
/// # Errors
///
/// [`Error::ChromeVariable`] or [`Error::ChromeNotFound`].
pub(crate) fn choose(variable: Option<&str>, fixed: &[&str]) -> Result<PathBuf, Error> {
    if let Some(value) = variable {
        return check_executable(Path::new(value)).map_err(|problem| Error::ChromeVariable {
            value: value.to_owned(),
            problem,
        });
    }
    let mut tried = Vec::new();
    for entry in fixed {
        match check_executable(Path::new(entry)) {
            Ok(canonical) => return Ok(prefer_real_binary(canonical)),
            Err(problem) => tried.push((PathBuf::from(entry), problem)),
        }
    }
    Err(Error::ChromeNotFound { tried })
}

/// Parses the output of `--version`: a product name followed by the first dotted four-number group.
/// Returns `None` for anything else (no product text, three numbers, five numbers, non-digits).
pub(crate) fn parse_version(output: &str) -> Option<ChromeVersion> {
    let line = output.lines().find(|l| !l.trim().is_empty())?.trim();
    // The line is stored verbatim and printed: terminal control bytes are not a product name.
    if line.chars().any(char::is_control) {
        return None;
    }
    let mut product_seen = false;
    for token in line.split_whitespace() {
        if let Some(numbers) = four_numbers(token) {
            return product_seen.then(|| ChromeVersion {
                full: line.to_owned(),
                numbers,
            });
        }
        product_seen = true;
    }
    None
}

fn four_numbers(token: &str) -> Option<[u32; 4]> {
    let mut parts = token.split('.');
    let mut out = [0_u32; 4];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// The allow-list environment of the `--version` run: `PATH` (copied), `HOME` and `TMPDIR` set to `dir`,
/// `TZ=UTC`. No `FONTCONFIG_FILE`.
pub(crate) fn version_env(
    parent_env: &BTreeMap<String, String>,
    dir: &Path,
) -> BTreeMap<String, String> {
    let dir = dir.to_string_lossy().into_owned();
    let mut env = BTreeMap::new();
    if let Some(path) = parent_env.get("PATH") {
        env.insert("PATH".to_owned(), path.clone());
    }
    env.insert("HOME".to_owned(), dir.clone());
    env.insert("TMPDIR".to_owned(), dir);
    env.insert("TZ".to_owned(), "UTC".to_owned());
    env
}

/// How many times a busy executable is retried.
const BUSY_RETRIES: u8 = 5;

/// Starts the `--version` run. A script that another test thread has just written is refused with
/// `ETXTBSY` while a concurrent `fork` in a third thread still holds the script's write descriptor, and
/// so is a binary that is open for writing; the first clears within microseconds, so the start is
/// retried up to [`BUSY_RETRIES`] times, never more. `on_busy` is called before each retry.
fn spawn_version(
    chrome: &Path,
    env: &BTreeMap<String, String>,
    mut on_busy: impl FnMut(),
) -> std::io::Result<std::process::Child> {
    let mut attempts = 0_u8;
    loop {
        let spawned = Command::new(chrome)
            .args(version_args())
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match spawned {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempts < BUSY_RETRIES =>
            {
                attempts = attempts.saturating_add(1);
                on_busy();
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

/// The size of one read of [`drain_available`].
const DRAIN_CHUNK: usize = 1024;

/// Reads whatever the non-blocking `stdout` holds right now into `out` (at most `cap` bytes are kept;
/// the rest is read and discarded so the child is never blocked or sent SIGPIPE). Returns `true` at the
/// end of the input, `false` when it would block **or when `cap` plus one chunk has been read in this
/// call**: a writer that keeps the pipe full (`yes`) has neither an end nor a `WouldBlock`, and an
/// unbounded loop here would never let the caller look at the exit guard again.
fn drain_available<R: Read>(stdout: &mut R, out: &mut Vec<u8>, cap: u64) -> std::io::Result<bool> {
    let cap = usize::try_from(cap).unwrap_or(usize::MAX);
    let bound = cap.saturating_add(DRAIN_CHUNK);
    let mut read_total = 0_usize;
    let mut chunk = [0_u8; DRAIN_CHUNK];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                let room = cap.saturating_sub(out.len());
                out.extend_from_slice(chunk.get(..n.min(room)).unwrap_or_default());
                read_total = read_total.saturating_add(n);
                if read_total >= bound {
                    return Ok(false);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Reads of `pipe` return at once from now on.
fn set_nonblocking(pipe: impl std::os::fd::AsFd) -> std::io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(&pipe)?;
    rustix::fs::fcntl_setfl(&pipe, flags | rustix::fs::OFlags::NONBLOCK)?;
    Ok(())
}

/// Runs `<chrome> --version` (with the safety switches and the allow-list environment). `exit_guard`
/// bounds how long the process may run; the pipe is read without blocking and every read round is
/// bounded (`drain_available`), so once the process has exited everything it wrote is already there, and
/// a descendant that keeps the pipe open, or one that floods it, cannot hold the answer back.
///
/// # Errors
///
/// [`Error::ChromeVersion`] with the observed cause.
pub(crate) fn run_version(
    chrome: &Path,
    env: &BTreeMap<String, String>,
    exit_guard: Duration,
) -> Result<ChromeVersion, Error> {
    let is_over = |elapsed, _: &[u8], _: &[u8]| elapsed >= exit_guard;
    run_version_with(chrome, env, exit_guard, || {}, is_over)
}

/// [`run_version`] that ends when `is_over` says so, which sees the time since the start and what was read of both outputs.
/// A test has its own; `exit_guard` is what the error names.
fn run_version_with(
    chrome: &Path,
    env: &BTreeMap<String, String>,
    exit_guard: Duration,
    on_busy: impl FnMut(),
    is_over: impl Fn(Duration, &[u8], &[u8]) -> bool,
) -> Result<ChromeVersion, Error> {
    let fail = |problem| Error::ChromeVersion {
        path: chrome.to_path_buf(),
        problem,
    };
    let mut child =
        spawn_version(chrome, env, on_busy).map_err(|e| fail(VersionProblem::Run(e)))?;
    let reap = |child: &mut std::process::Child| {
        // The child may already be gone.
        let _kill = child.kill();
        let _reap = child.wait();
    };
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        reap(&mut child);
        return Err(fail(VersionProblem::Run(std::io::Error::other(
            "stdout and stderr were not piped",
        ))));
    };
    if let Err(e) = set_nonblocking(&stdout).and_then(|()| set_nonblocking(&stderr)) {
        reap(&mut child);
        return Err(fail(VersionProblem::Run(e)));
    }
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    let started = Instant::now();
    let status = loop {
        let drained = drain_available(&mut stdout, &mut out, VERSION_OUTPUT_CAP)
            .and_then(|_| drain_available(&mut stderr, &mut errors, VERSION_OUTPUT_CAP));
        if let Err(e) = drained {
            reap(&mut child);
            return Err(fail(VersionProblem::Run(e)));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if is_over(started.elapsed(), &out, &errors) => {
                reap(&mut child);
                out.append(&mut errors);
                return Err(fail(VersionProblem::Timeout {
                    guard: exit_guard,
                    wrote: crate::error::escape_controls(String::from_utf8_lossy(&out).trim()),
                }));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                reap(&mut child);
                return Err(fail(VersionProblem::Run(e)));
            }
        }
    };
    // Everything the process wrote before it exited is in the pipe: take it, whatever a descendant that
    // inherited the pipe does afterwards.
    if let Err(e) = drain_available(&mut stdout, &mut out, VERSION_OUTPUT_CAP) {
        return Err(fail(VersionProblem::Run(e)));
    }
    if !status.success() {
        return Err(fail(VersionProblem::Status(status.to_string())));
    }
    let text = String::from_utf8_lossy(&out);
    if text.trim().is_empty() {
        return Err(fail(VersionProblem::NoOutput));
    }
    parse_version(&text).ok_or_else(|| {
        fail(VersionProblem::Unparsable(crate::error::escape_controls(
            text.trim(),
        )))
    })
}

#[cfg(test)]
#[path = "discover_tests.rs"]
mod tests;
