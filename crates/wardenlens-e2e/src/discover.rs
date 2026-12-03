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

/// The `--version` hang guard.
pub(crate) const VERSION_GUARD: Duration = Duration::from_secs(5);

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

/// Runs `<chrome> --version` (with the safety switches and the allow-list environment) under `guard`.
///
/// # Errors
///
/// [`Error::ChromeVersion`] with the observed cause.
pub(crate) fn run_version(
    chrome: &Path,
    env: &BTreeMap<String, String>,
    guard: Duration,
) -> Result<ChromeVersion, Error> {
    let fail = |problem| Error::ChromeVersion {
        path: chrome.to_path_buf(),
        problem,
    };
    let mut child = Command::new(chrome)
        .args(version_args())
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| fail(VersionProblem::Run(e)))?;
    let Some(stdout) = child.stdout.take() else {
        let _kill = child.kill();
        let _reap = child.wait();
        return Err(fail(VersionProblem::Run(std::io::Error::other(
            "stdout was not piped",
        ))));
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut stdout = stdout;
        let mut out = Vec::new();
        let read = (&mut stdout).take(VERSION_OUTPUT_CAP).read_to_end(&mut out);
        // Keep draining so a chatty stand-in is not killed by SIGPIPE; the hang guard bounds this.
        let drained = std::io::copy(&mut stdout, &mut std::io::sink());
        // The receiver may be gone after a timeout; nobody is left to tell.
        let _gone = tx.send(read.and(drained.map(|_| ())).map(|()| out));
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= guard => {
                // Killing the direct child is enough: a stand-in that forks would hold the pipe, so the
                // reader is abandoned rather than joined.
                let _kill = child.kill();
                let _reap = child.wait();
                return Err(fail(VersionProblem::Timeout));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(fail(VersionProblem::Run(e))),
        }
    };
    let bytes = match rx.recv_timeout(guard) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => return Err(fail(VersionProblem::Run(e))),
        Err(_) => return Err(fail(VersionProblem::Timeout)),
    };
    if !status.success() {
        return Err(fail(VersionProblem::Status(status.to_string())));
    }
    let text = String::from_utf8_lossy(&bytes);
    parse_version(&text).ok_or_else(|| fail(VersionProblem::Unparsable(text.trim().to_owned())))
}

#[cfg(test)]
#[path = "discover_tests.rs"]
mod tests;
