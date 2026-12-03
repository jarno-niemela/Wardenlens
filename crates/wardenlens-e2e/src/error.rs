//! The harness error type. One variant per observed cause (ERR-6); the Chrome-discovery messages follow
//! ADR 0011 section 2 ("one line that names the variable, the path or the list tried, and the observed
//! cause").

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Why a file the harness needs cannot be used.
#[derive(Debug)]
#[non_exhaustive]
pub enum FileProblem {
    /// `metadata`, `canonicalize` or a read failed; the OS error is the cause.
    Io(io::Error),
    /// It exists but is not a regular file (a directory, a device).
    NotRegularFile,
    /// The value is set but is not valid UTF-8, so it cannot be used (and is never silently ignored).
    NotUtf8,
    /// It is a regular file without any execute bit.
    NotExecutable {
        /// The permission bits (`mode & 0o777`).
        mode: u32,
    },
}

impl fmt::Display for FileProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::NotRegularFile => f.write_str("not a regular file"),
            Self::NotUtf8 => f.write_str("the value is not valid UTF-8"),
            Self::NotExecutable { mode } => {
                write!(f, "not executable (mode {mode:o})")
            }
        }
    }
}

/// Why `<chrome> --version` did not give a usable answer.
#[derive(Debug)]
#[non_exhaustive]
pub enum VersionProblem {
    /// The process could not be started or its output not read.
    Run(io::Error),
    /// It was still running after the hang guard and was killed.
    Timeout {
        /// The hang guard.
        guard: Duration,
    },
    /// It exited successfully but printed no complete line within the guard.
    NoOutput,
    /// It exited with a failure status.
    Status(String),
    /// It printed something without a product name followed by a four-number version.
    Unparsable(String),
}

impl fmt::Display for VersionProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run(e) => write!(f, "could not run it: {e}"),
            Self::Timeout { guard } => write!(f, "no answer within {guard:?}, killed"),
            Self::NoOutput => f.write_str("exited but printed no version line"),
            Self::Status(s) => write!(f, "exited with {s}"),
            Self::Unparsable(out) => write!(
                f,
                "printed {out:?}, which is not a product name followed by major.minor.build.patch"
            ),
        }
    }
}

/// Everything the harness can fail with.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A path that must be UTF-8 (it becomes a Chrome argument) is not.
    #[error("wardenlens-e2e: path {0:?} is not valid UTF-8 and cannot be passed to Chrome")]
    NonUtf8Path(PathBuf),

    /// `WARDENLENS_CHROME` is set and does not name a usable file; it alone is used, never a fallback.
    #[error(
        "wardenlens-e2e: cannot run Chrome: WARDENLENS_CHROME={value}: {problem}; install Google Chrome or set WARDENLENS_CHROME to a Chrome or Chromium executable (ADR 0011)"
    )]
    ChromeVariable {
        /// The value as given.
        value: String,
        /// The observed cause.
        problem: FileProblem,
    },

    /// `WARDENLENS_CHROME` is unset and no entry of the fixed list is usable.
    #[error(
        "wardenlens-e2e: cannot run Chrome: WARDENLENS_CHROME is not set and none of the fixed list is usable ({}); install Google Chrome or set WARDENLENS_CHROME to a Chrome or Chromium executable (ADR 0011)",
        format_tried(.tried)
    )]
    ChromeNotFound {
        /// Each fixed-list path with the cause it was refused for.
        tried: Vec<(PathBuf, FileProblem)>,
    },

    /// `/bin/sh` is missing or not executable; the pipe launch needs it.
    #[error("{}", shell_message(.problem))]
    ShellUnusable {
        /// The observed cause.
        problem: FileProblem,
    },

    /// `<chrome> --version` failed or printed something unrecognisable.
    #[error(
        "wardenlens-e2e: cannot run Chrome: {path:?} --version: {problem}; set WARDENLENS_CHROME to a Chrome or Chromium executable (ADR 0011)"
    )]
    ChromeVersion {
        /// The canonical path that was run.
        path: PathBuf,
        /// The observed cause.
        problem: VersionProblem,
    },

    /// A variable that must be passed on as text is set but is not valid UTF-8.
    #[error("wardenlens-e2e: {name} is set but is not valid UTF-8; fix or unset it")]
    NonUtf8Variable {
        /// The variable name.
        name: &'static str,
    },

    /// The blocking task that finds and validates Chrome did not finish (it panicked or was cancelled).
    #[error("wardenlens-e2e: the Chrome preparation task did not finish: {0}")]
    PrepareTask(String),

    /// A harness thread could not be started; Chrome was killed and its directory removed.
    #[error("wardenlens-e2e: cannot start the {name} thread: {source}")]
    Thread {
        /// The thread's role.
        name: &'static str,
        /// The OS error.
        source: io::Error,
    },

    /// A directory or file of the per-browser layout could not be created, written or removed.
    #[error("wardenlens-e2e: {what} {path:?}: {source}")]
    Layout {
        /// What was being done, for example `creating`.
        what: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The OS error.
        source: io::Error,
    },

    /// Chrome could not be started.
    #[error("wardenlens-e2e: cannot start Chrome {path:?} through /bin/sh: {source}")]
    Spawn {
        /// The canonical Chrome path.
        path: PathBuf,
        /// The OS error.
        source: io::Error,
    },

    /// The connection to Chrome is gone: the pipe ended or the process exited. The text carries the
    /// exit status and the stderr tail when known.
    #[error("wardenlens-e2e: Chrome connection closed: {0}")]
    Closed(String),

    /// A command got no answer within the hang guard.
    #[error("wardenlens-e2e: {method} got no answer within {secs} s (hang guard)")]
    CommandTimeout {
        /// The CDP method.
        method: String,
        /// The guard, in seconds.
        secs: u64,
    },

    /// Chrome answered a command with a protocol error.
    #[error("wardenlens-e2e: {method} failed: {message} (code {code})")]
    Remote {
        /// The CDP method.
        method: String,
        /// Chrome's error code.
        code: i64,
        /// Chrome's error message.
        message: String,
    },

    /// More commands were waiting for the writer thread than its bounded channel holds.
    #[error("wardenlens-e2e: CDP write backlog: more than {capacity} frames waiting")]
    WriteBacklog {
        /// The channel capacity.
        capacity: usize,
    },

    /// A response or event did not have the shape the harness needs.
    #[error("wardenlens-e2e: unexpected CDP message: {0}")]
    Protocol(String),

    /// Chrome did not answer its first command within the launch guard.
    #[error("wardenlens-e2e: Chrome gave no protocol answer within {guard:?}: {detail}")]
    LaunchTimeout {
        /// The guard.
        guard: Duration,
        /// Exit status and stderr tail as far as known.
        detail: String,
    },

    /// `/proc/<pid>/cmdline` of the running Chrome differs from the committed list.
    #[error(
        "wardenlens-e2e: Chrome's command line differs from chrome-args.txt at argument {index}: expected {expected:?}, found {found:?}; Chrome was killed"
    )]
    CommandLineMismatch {
        /// Index into `argv[1..]` of the first difference.
        index: usize,
        /// The committed entry, if any.
        expected: Option<String>,
        /// The running entry, if any.
        found: Option<String>,
    },

    /// `/proc/<pid>/cmdline` is longer than the harness reads, so it cannot be compared; Chrome was killed.
    #[error(
        "wardenlens-e2e: /proc/{pid}/cmdline is longer than {cap} bytes and cannot be compared with chrome-args.txt; Chrome was killed"
    )]
    CmdlineTooLong {
        /// The Chrome pid.
        pid: u32,
        /// The read cap, in bytes.
        cap: u64,
    },

    /// `/proc/<pid>/exe` is not the Chrome binary that was validated; Chrome was killed.
    #[error(
        "wardenlens-e2e: Chrome runs {found} but {expected:?} was validated; Chrome was killed"
    )]
    ExeMismatch {
        /// The validated canonical path.
        expected: PathBuf,
        /// What `/proc/<pid>/exe` named, or the read error.
        found: String,
    },

    /// `/proc/<pid>/cmdline` could not be read.
    #[error("wardenlens-e2e: cannot read /proc/{pid}/cmdline: {source}")]
    ProcRead {
        /// The Chrome pid.
        pid: u32,
        /// The OS error.
        source: io::Error,
    },

    /// The starting browser does not have exactly one page target.
    #[error(
        "wardenlens-e2e: expected exactly one page target in the starting Chrome, found: {listed}"
    )]
    StartingTargets {
        /// The target list as `type url` pairs.
        listed: String,
    },

    /// A target of a type the harness does not allow was attached.
    #[error("wardenlens-e2e: unexpected {kind} target attached: {url}")]
    UnexpectedTarget {
        /// The CDP target type.
        kind: String,
        /// Its URL.
        url: String,
    },

    /// Chrome did not exit after `Browser.close` and a kill.
    #[error("wardenlens-e2e: Chrome did not exit within {guard:?} of the kill")]
    ExitTimeout {
        /// The guard.
        guard: Duration,
    },

    /// Processes still name the browser directory after the teardown scan expired.
    #[error("wardenlens-e2e: processes {pids:?} still name {dir:?} after {guard:?}")]
    ProcessesRemain {
        /// The per-browser directory.
        dir: PathBuf,
        /// The surviving pids.
        pids: Vec<u32>,
        /// The scan guard.
        guard: Duration,
    },

    /// The per-browser directory still exists after removal and a repeat.
    #[error("wardenlens-e2e: {dir:?} still exists after removal: {detail}")]
    DirRemains {
        /// The per-browser directory.
        dir: PathBuf,
        /// The removal error, or that it was recreated.
        detail: String,
    },
}

fn format_tried(tried: &[(PathBuf, FileProblem)]) -> String {
    tried
        .iter()
        .map(|(p, why)| format!("{}: {why}", p.display()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn shell_message(problem: &FileProblem) -> String {
    match problem {
        FileProblem::Io(e) if e.kind() == io::ErrorKind::NotFound => {
            "wardenlens-e2e: /bin/sh is missing; the pipe launch needs it (ADR 0011)".to_owned()
        }
        other => {
            format!(
                "wardenlens-e2e: /bin/sh is unusable: {other}; the pipe launch needs it (ADR 0011)"
            )
        }
    }
}

/// Text from Chrome (its stderr, protocol error messages, target types and URLs) is untrusted and ends up
/// in failure messages printed to a terminal: every control
/// character (C0, DEL, C1) is replaced by its Rust escape, so an escape sequence or a carriage return
/// cannot rewrite what the developer sees.
pub(crate) fn escape_controls(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}
