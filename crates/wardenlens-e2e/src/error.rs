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
        /// What it had written until then, output and then errors, escaped.
        wrote: String,
    },
    /// It exited successfully and printed nothing but whitespace. (A final line without a newline is
    /// accepted once the process has exited.)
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
            Self::Timeout { guard, wrote } => {
                let wrote = if wrote.is_empty() { "nothing" } else { wrote };
                write!(f, "no answer within {guard:?}, killed; it wrote: {wrote}")
            }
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

    /// `WARDENLENS_UI_DIST` names another bundle inside `scripts/gate-ui`'s run (a forced cargo `[env]` entry).
    #[error(
        "wardenlens-e2e: WARDENLENS_UI_DIST={} is refused because {variable} is set (scripts/gate-ui tests only the bundle it built, {}); a cargo config [env] entry with force = true or the environment pointed the run elsewhere",
        escape_controls(&path.display().to_string()),
        escape_controls(&expected.display().to_string())
    )]
    UiDistInGate {
        /// The marker variable that is set.
        variable: &'static str,
        /// The path asked for.
        path: PathBuf,
        /// The only path accepted.
        expected: PathBuf,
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

    /// The state of a test's backend could not be built: a seeded name or id is not valid, or is seeded
    /// twice.
    #[error("wardenlens-e2e: cannot seed the test world: {0}")]
    World(String),

    /// The test's HTTP server could not be started or reached.
    #[error("wardenlens-e2e: the test server: {what}: {source}")]
    Server {
        /// What was being done.
        what: &'static str,
        /// The OS error.
        source: io::Error,
    },

    /// A screenshot did not pass its baseline check, or the baselines directory is inconsistent.
    #[error(transparent)]
    Baseline(#[from] crate::baseline::BaselineError),

    /// The router, the session routes or the synthetic UI bundle could not be built.
    #[error("wardenlens-e2e: cannot build the test router: {0}")]
    Router(String),

    /// The test's page broke a no-network rule (ADR 0011 section 3): the end-of-test check found entries
    /// nobody expected, or an expected entry that never came. Every entry is listed.
    #[error("wardenlens-e2e: {}", format_violations(.unexpected, .missing))]
    Violations {
        /// The entries nothing expected.
        unexpected: Vec<String>,
        /// The expectations nothing matched.
        missing: Vec<String>,
    },

    /// A layer could not be enabled on the adopted page, so the test must not use it.
    #[error("wardenlens-e2e: cannot enable the {step} layer on the {kind} target: {cause}")]
    LayerSetup {
        /// The step that failed, for example `Fetch.enable`.
        step: String,
        /// The target type.
        kind: String,
        /// The observed cause.
        cause: String,
    },

    /// A wait did not hold within the hang guard (ADR 0011 section 5 item 6). The message lists what the page was
    /// still waiting for.
    #[error("wardenlens-e2e: {what} did not hold within {secs} s (hang guard){detail}")]
    WaitTimeout {
        /// What was waited for: the condition's text, or the settling of a width and a theme.
        what: String,
        /// The guard, in seconds.
        secs: u64,
        /// What was observed: the requests still in flight and the last error of the condition, already
        /// escaped and ready to follow the guard (empty when nothing is known).
        detail: String,
    },

    /// The page cannot be put at the width and theme asked for, or settled: a width outside what a viewport can
    /// be, or a session that is not the adopted page (only that one has the layers whose state a wait reads).
    #[error("wardenlens-e2e: cannot settle the page: {0}")]
    Settle(String),

    /// The page still moves after the freeze: an animation that is neither finished nor paused, a SMIL element,
    /// or an `<svg>` that does not pause (ADR 0011 section 5 item 4). Every problem is listed.
    #[error("wardenlens-e2e: the page is not frozen: {}", .problems.join("; "))]
    PageNotFrozen {
        /// What was found, escaped.
        problems: Vec<String>,
    },

    /// Two shots of the frozen page, 12 animation frames apart, differ (ADR 0011 section 5 item 4).
    #[error(
        "wardenlens-e2e: page not static: two shots 12 frames apart differ ({differing} bytes); {saved}"
    )]
    PageNotStatic {
        /// How many bytes differ (the longer shot's extra bytes count).
        differing: usize,
        /// Where both shots were written, or why they could not be.
        saved: String,
    },

    /// Chrome did not exit within the guard after the kill (SIGKILL of its process group).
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

fn format_violations(unexpected: &[String], missing: &[String]) -> String {
    let mut parts = Vec::new();
    if !unexpected.is_empty() {
        parts.push(format!(
            "the page broke the no-network rules ({} entries): {}",
            unexpected.len(),
            unexpected.join("; ")
        ));
    }
    if !missing.is_empty() {
        parts.push(format!(
            "expected but never reported ({} entries): {}",
            missing.len(),
            missing.join("; ")
        ));
    }
    parts.join(" | ")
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
/// in failure messages printed to a terminal: every control character (C0, DEL, C1) and every invisible
/// format character that can reorder or hide text (the Unicode bidi overrides, embeddings and isolates,
/// the marks, the zero-width characters, the line and paragraph separators) is replaced by its Rust
/// escape, so an escape sequence, a carriage return or a bidi override cannot rewrite what the developer
/// sees.
pub(crate) fn escape_controls(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() || is_invisible_format(c) {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

/// Every character Unicode marks `Default_Ignorable_Code_Point` or category `Cf`, plus the two line breaks
/// (`U+2028`, `U+2029`): characters that change how text is laid out or hide it. The list is written out
/// range by range (the standard library has no property lookup): soft hyphen, combining grapheme joiner,
/// Arabic number signs (`U+0600..=U+0605`), end of ayah, the Syriac abbreviation mark, the Arabic
/// pound and piastre marks, Kaithi number signs, the Egyptian hieroglyph format controls
/// (`U+13430..=U+13440`), Arabic letter mark, Hangul fillers, Khmer inherent vowels, the Mongolian free variation selectors and
/// vowel separator (`U+180B..=U+180F`), the zero-width and bidi marks (`U+200B..=U+200F`), the bidi
/// embeddings and overrides (`U+202A..=U+202E`), the word joiner, invisible operators and bidi isolates
/// and deprecated format controls (`U+2060..=U+206F`), the Hangul filler `U+3164`, the variation
/// selectors (`U+FE00..=U+FE0F`), the byte order mark, `U+FFA0`, the specials `U+FFF0..=U+FFFB`, the
/// shorthand format controls (`U+1BCA0..=U+1BCA3`), the musical format characters
/// (`U+1D173..=U+1D17A`), the tag characters and the supplementary variation selectors
/// (`U+E0000..=U+E0FFF`).
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{13440}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}
