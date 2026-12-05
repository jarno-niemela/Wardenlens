//! Baselines, sidecars and blessing (ADR 0011 section 6).
//!
//! A baseline is `baselines/<page>.<width>.<theme>.png` as Chrome wrote it, with one sidecar
//! `<page>.<width>.<theme>.chrome` holding the full version string of the Chrome that wrote it. The version
//! only ever changes a failure message, never a verdict. `WARDENLENS_BLESS=1` rewrites a baseline whose
//! comparison failed or that does not exist (never one inside the tolerance), the PNG first and the sidecar
//! last, each by temporary file and rename, and is refused when `CI` or `GITHUB_ACTIONS` is set.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::compare::{Mismatch, Verdict, compare, diff_image};
use crate::error::escape_controls;
use crate::png::{self, Image, PngError};
use crate::waits::Theme;

/// The command that blesses (printed in every failure that blessing would fix).
pub const BLESS_COMMAND: &str =
    "WARDENLENS_BLESS=1 cargo test -p wardenlens-e2e --locked --tests -- --ignored";

/// The widths of the matrix (ADR 0011 section 7); the height is 800.
pub const MATRIX_WIDTHS: [u32; 5] = [360, 768, 1280, 1920, 2560];

/// The themes of the matrix, in the order the shots are taken.
pub const MATRIX_THEMES: [Theme; 2] = [Theme::Light, Theme::Dark];

/// The pages that have a matrix of committed baselines. A page is added here by the ticket that adds it, and
/// the unused-baseline test then expects its ten files.
pub const BASELINE_PAGES: &[&str] = &["shell"];

/// The largest baseline or screenshot file the harness reads (SEC-2); a Chrome shot is tens of kilobytes.
pub const MAX_PNG_BYTES: u64 = 8 * 1024 * 1024;

/// The longest sidecar that is read: a version line is far shorter.
pub const MAX_SIDECAR_BYTES: u64 = 256;

/// The file stem of one baseline, for example `shell.360.light`.
#[must_use]
pub fn baseline_name(page: &str, width: u32, theme: Theme) -> String {
    format!("{page}.{width}.{}", theme.as_str())
}

/// The ten names of one page's matrix, in the order of the shots.
#[must_use]
pub fn matrix_names(page: &str) -> Vec<String> {
    MATRIX_WIDTHS
        .iter()
        .flat_map(|w| {
            MATRIX_THEMES
                .iter()
                .map(move |t| baseline_name(page, *w, *t))
        })
        .collect()
}

/// Every baseline name the tests use: the matrix of each page of [`BASELINE_PAGES`].
#[must_use]
pub fn used_names() -> Vec<String> {
    BASELINE_PAGES
        .iter()
        .flat_map(|p| matrix_names(p))
        .collect()
}

/// The committed baselines: `crates/wardenlens-e2e/baselines`.
#[must_use]
pub fn baselines_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("baselines")
}

/// Why a baseline check failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BaselineError {
    /// `WARDENLENS_BLESS=1` while a CI variable is set.
    #[error(
        "wardenlens-e2e: WARDENLENS_BLESS=1 is refused because {variable} is set (a CI run must never rewrite baselines); bless on a developer machine and commit the files"
    )]
    BlessInCi {
        /// The variable that is set.
        variable: &'static str,
    },
    /// A baseline name that is not a plain file stem.
    #[error(
        "wardenlens-e2e: {name:?} is not a baseline name (lower-case letters, digits, '.' and '-', no '..', at most 64 characters)"
    )]
    BadName {
        /// The name as given.
        name: String,
    },
    /// The baseline PNG does not exist.
    #[error(
        "wardenlens-e2e: baseline {name}.png does not exist; run the blessing command: {BLESS_COMMAND}"
    )]
    Missing {
        /// The baseline stem.
        name: String,
    },
    /// The baseline exists and has no sidecar.
    #[error(
        "wardenlens-e2e: baseline {name}.png has no {name}.chrome; run the blessing command: {BLESS_COMMAND}"
    )]
    SidecarMissing {
        /// The baseline stem.
        name: String,
    },
    /// The sidecar is not a one-line version string.
    #[error(
        "wardenlens-e2e: {name}.chrome is not a one-line Chrome version string: {problem}; run the blessing command: {BLESS_COMMAND}"
    )]
    SidecarInvalid {
        /// The baseline stem.
        name: String,
        /// What is wrong with it.
        problem: SidecarProblem,
    },
    /// A baseline or sidecar file that is over its size bound.
    #[error("wardenlens-e2e: {path:?} is more than {max} bytes; refusing to read it")]
    TooLarge {
        /// The file.
        path: PathBuf,
        /// The bound.
        max: u64,
    },
    /// The screenshot is not a PNG the decoder accepts.
    #[error("wardenlens-e2e: the screenshot for {name} is not a PNG the harness can read: {cause}")]
    ActualUnreadable {
        /// The baseline stem.
        name: String,
        /// The decoder's error.
        cause: PngError,
    },
    /// The screenshot does not match the baseline.
    #[error("{message}")]
    Differs {
        /// The whole failure message.
        message: String,
    },
    /// A file could not be read, written, renamed or removed.
    #[error("wardenlens-e2e: {what} {path:?}: {source}")]
    Io {
        /// What was being done.
        what: &'static str,
        /// The file.
        path: PathBuf,
        /// The OS error.
        source: io::Error,
    },
    /// The directory holds files no test names, or lacks files a test needs.
    #[error("wardenlens-e2e: the baselines directory is inconsistent: {}", .problems.join("; "))]
    Audit {
        /// One entry per problem.
        problems: Vec<String>,
    },
}

/// What is wrong with a sidecar.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SidecarProblem {
    /// Empty, or only whitespace.
    Empty,
    /// Longer than [`MAX_SIDECAR_BYTES`].
    TooLong,
    /// Not UTF-8.
    NotUtf8,
    /// More than one line.
    ManyLines,
    /// A control character in the line.
    ControlCharacter,
}

impl std::fmt::Display for SidecarProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "it is empty",
            Self::TooLong => "it is longer than 256 bytes",
            Self::NotUtf8 => "it is not UTF-8",
            Self::ManyLines => "it has more than one line",
            Self::ControlCharacter => "it holds a control character",
        })
    }
}

/// The text of a sidecar for `version`: the version and one newline.
#[must_use]
pub fn format_sidecar(version: &str) -> String {
    format!("{version}\n")
}

/// Reads a sidecar: one line (a final newline is allowed), non-empty, no control character.
///
/// # Errors
///
/// The [`SidecarProblem`] found.
pub fn parse_sidecar(bytes: &[u8]) -> Result<String, SidecarProblem> {
    if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_SIDECAR_BYTES) {
        return Err(SidecarProblem::TooLong);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| SidecarProblem::NotUtf8)?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return Err(SidecarProblem::ManyLines);
    }
    if line.chars().any(char::is_control) {
        return Err(SidecarProblem::ControlCharacter);
    }
    if line.trim().is_empty() {
        return Err(SidecarProblem::Empty);
    }
    Ok(line.to_owned())
}

/// Whether this environment blesses: `WARDENLENS_BLESS` is exactly `1`. `get` reads one variable.
///
/// # Errors
///
/// [`BaselineError::BlessInCi`] when it blesses and `CI` or `GITHUB_ACTIONS` is set to anything non-empty.
pub fn bless_requested(get: impl Fn(&str) -> Option<String>) -> Result<bool, BaselineError> {
    if get("WARDENLENS_BLESS").as_deref() != Some("1") {
        return Ok(false);
    }
    for variable in ["CI", "GITHUB_ACTIONS"] {
        if get(variable).is_some_and(|v| !v.is_empty()) {
            return Err(BaselineError::BlessInCi { variable });
        }
    }
    Ok(true)
}

/// A baseline name is a plain stem: no path separator can be in it.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

fn io_err(what: &'static str, path: &Path, source: io::Error) -> BaselineError {
    BaselineError::Io {
        what,
        path: path.to_owned(),
        source,
    }
}

/// Reads `path` bounded by `max`; `None` when it does not exist.
fn read_bounded(path: &Path, max: u64) -> Result<Option<Vec<u8>>, BaselineError> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err("reading", path, e)),
    };
    let mut bytes = Vec::new();
    file.take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| io_err("reading", path, e))?;
    if u64::try_from(bytes.len()).map_or(true, |n| n > max) {
        return Err(BaselineError::TooLarge {
            path: path.to_owned(),
            max,
        });
    }
    Ok(Some(bytes))
}

/// Writes `bytes` to `path` by a temporary file in the same directory and a rename.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), BaselineError> {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let tmp = path.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        // The error of the write is the one that matters; a leftover temporary file is only noise.
        let _removed = fs::remove_file(&tmp);
        return Err(io_err("writing", path, e));
    }
    Ok(())
}

/// What a check did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The screenshot matches the baseline.
    Matched,
    /// The files that were written (and removed) by a bless, in the order they were written.
    Blessed(Vec<PathBuf>),
}

/// The baselines of one run: where they are, where failures go, whether this run blesses and which Chrome
/// is running.
#[derive(Debug, Clone)]
pub struct Baselines {
    dir: PathBuf,
    diff_dir: PathBuf,
    bless: bool,
    chrome: String,
}

impl Baselines {
    /// The committed baselines, failures into `diff_dir`, blessing as the environment says.
    ///
    /// # Errors
    ///
    /// [`BaselineError::BlessInCi`].
    pub fn from_env(diff_dir: PathBuf, chrome_version: &str) -> Result<Self, BaselineError> {
        Self::from_vars(|k| std::env::var(k).ok(), diff_dir, chrome_version)
    }

    /// [`Baselines::from_env`] reading its variables through `get`.
    ///
    /// # Errors
    ///
    /// [`BaselineError::BlessInCi`].
    pub fn from_vars(
        get: impl Fn(&str) -> Option<String>,
        diff_dir: PathBuf,
        chrome_version: &str,
    ) -> Result<Self, BaselineError> {
        let bless = bless_requested(get)?;
        Ok(Self::new(baselines_dir(), diff_dir, bless, chrome_version))
    }

    /// Whether this run blesses.
    #[must_use]
    pub fn blesses(&self) -> bool {
        self.bless
    }

    /// Baselines in `dir` (for the tests of this module: a temporary directory).
    #[must_use]
    pub fn new(dir: PathBuf, diff_dir: PathBuf, bless: bool, chrome_version: &str) -> Self {
        Self {
            dir,
            diff_dir,
            bless,
            chrome: chrome_version.to_owned(),
        }
    }

    fn png_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.png"))
    }

    fn sidecar_path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.chrome"))
    }

    /// The sidecar of `name`: `Ok(None)` when it does not exist.
    fn sidecar(&self, name: &str) -> Result<Option<String>, BaselineError> {
        match read_bounded(&self.sidecar_path(name), MAX_SIDECAR_BYTES)? {
            None => Ok(None),
            Some(bytes) => {
                parse_sidecar(&bytes)
                    .map(Some)
                    .map_err(|problem| BaselineError::SidecarInvalid {
                        name: name.to_owned(),
                        problem,
                    })
            }
        }
    }

    /// Compares `actual_png` (what Chrome wrote) with baseline `name`.
    ///
    /// Equal bytes pass; otherwise both are decoded and compared with the tolerance. A bless run rewrites the
    /// baseline only when it does not exist or the comparison failed, and rewrites a missing or unreadable
    /// sidecar next to one that matches; without it the check fails and names the command.
    ///
    /// # Errors
    ///
    /// See [`BaselineError`].
    pub fn check(&self, name: &str, actual_png: &[u8]) -> Result<Outcome, BaselineError> {
        if !valid_name(name) {
            return Err(BaselineError::BadName {
                name: name.to_owned(),
            });
        }
        let actual = png::decode(actual_png).map_err(|cause| BaselineError::ActualUnreadable {
            name: name.to_owned(),
            cause,
        })?;
        let stored = read_bounded(&self.png_path(name), MAX_PNG_BYTES)?;
        let Some(stored) = stored else {
            return self.bless_or(
                name,
                actual_png,
                BaselineError::Missing {
                    name: name.to_owned(),
                },
            );
        };
        // The byte-equal fast path; otherwise decode the baseline (a damaged one is a failed comparison).
        let verdict = if stored == actual_png {
            Verdict::Match
        } else {
            match png::decode(&stored) {
                Ok(baseline) => compare(&baseline, &actual),
                Err(cause) => return self.unreadable_baseline(name, actual_png, &actual, &cause),
            }
        };
        match verdict {
            Verdict::Match => self.matched(name),
            failed => self.failed(name, actual_png, &stored, &actual, failed),
        }
    }

    fn matched(&self, name: &str) -> Result<Outcome, BaselineError> {
        let sidecar = self.sidecar(name);
        match sidecar {
            Ok(Some(_)) => Ok(Outcome::Matched),
            Ok(None) => self.repair_sidecar(
                name,
                BaselineError::SidecarMissing {
                    name: name.to_owned(),
                },
            ),
            Err(e @ BaselineError::SidecarInvalid { .. }) => self.repair_sidecar(name, e),
            Err(e) => Err(e),
        }
    }

    /// A bless run writes only the sidecar (the PNG is inside the tolerance and is not touched); otherwise `why`.
    fn repair_sidecar(&self, name: &str, why: BaselineError) -> Result<Outcome, BaselineError> {
        if !self.bless {
            return Err(why);
        }
        let mut written = vec![self.write_sidecar(name)?];
        written.extend(self.remove_orphans()?);
        Ok(Outcome::Blessed(written))
    }

    fn write_sidecar(&self, name: &str) -> Result<PathBuf, BaselineError> {
        let path = self.sidecar_path(name);
        write_atomic(&path, format_sidecar(&self.chrome).as_bytes())?;
        Ok(path)
    }

    /// Bless: the PNG first, the sidecar last. Without a bless: `why`.
    fn bless_or(
        &self,
        name: &str,
        actual_png: &[u8],
        why: BaselineError,
    ) -> Result<Outcome, BaselineError> {
        if !self.bless {
            return Err(why);
        }
        fs::create_dir_all(&self.dir).map_err(|e| io_err("creating", &self.dir, e))?;
        let png_path = self.png_path(name);
        write_atomic(&png_path, actual_png)?;
        let mut written = vec![png_path, self.write_sidecar(name)?];
        written.extend(self.remove_orphans()?);
        Ok(Outcome::Blessed(written))
    }

    fn unreadable_baseline(
        &self,
        name: &str,
        actual_png: &[u8],
        actual: &Image,
        cause: &PngError,
    ) -> Result<Outcome, BaselineError> {
        let message = format!(
            "wardenlens-e2e: baseline {name}.png is not a readable PNG ({cause}); run the blessing command: {BLESS_COMMAND}"
        );
        let _written = self.write_actual(name, actual_png, actual, None);
        self.bless_or(name, actual_png, BaselineError::Differs { message })
    }

    fn failed(
        &self,
        name: &str,
        actual_png: &[u8],
        stored: &[u8],
        actual: &Image,
        verdict: Verdict,
    ) -> Result<Outcome, BaselineError> {
        if self.bless {
            return self.bless_or(
                name,
                actual_png,
                BaselineError::Differs {
                    message: String::new(),
                },
            );
        }
        let baseline = png::decode(stored).ok();
        let written = self.write_actual(name, actual_png, actual, baseline.as_ref());
        let what = match verdict {
            Verdict::SizeDiffers { baseline, actual } => format!(
                "the screenshot is {}x{} and the baseline {}x{}",
                actual.0, actual.1, baseline.0, baseline.1
            ),
            Verdict::Mismatch(Mismatch {
                count,
                bounds: (l, t, r, b),
            }) => format!(
                "{count} pixel(s) differ by more than {} per channel, within x {l}..={r}, y {t}..={b}",
                crate::compare::CHANNEL_TOLERANCE
            ),
            Verdict::Match => String::from("no difference"),
        };
        let version = self.version_note(name);
        let files = match written {
            Ok(paths) => format!(
                "; the screenshot and the diff are in {}",
                paths
                    .iter()
                    .map(|p| escape_controls(&p.display().to_string()))
                    .collect::<Vec<_>>()
                    .join(" and ")
            ),
            Err(e) => format!("; the diff could not be written: {e}"),
        };
        Err(BaselineError::Differs {
            message: format!(
                "wardenlens-e2e: {name} does not match baseline {name}.png: {what}{files}{version}; to accept the new picture run: {BLESS_COMMAND}"
            ),
        })
    }

    /// `; baseline was blessed with <sidecar>, this is <now>: re-bless if the diff is only anti-aliasing` when
    /// the sidecar names another version; nothing when it names this one or cannot be read.
    fn version_note(&self, name: &str) -> String {
        match self.sidecar(name) {
            Ok(Some(blessed)) if blessed != self.chrome => format!(
                "; baseline was blessed with {}, this is {}: re-bless if the diff is only anti-aliasing",
                escape_controls(&blessed),
                escape_controls(&self.chrome)
            ),
            Ok(Some(_) | None) | Err(_) => String::new(),
        }
    }

    /// Writes `<name>.actual.png` and, when the baseline could be read and has the same size,
    /// `<name>.diff.png` to the diff directory. Returns the paths written.
    fn write_actual(
        &self,
        name: &str,
        actual_png: &[u8],
        actual: &Image,
        baseline: Option<&Image>,
    ) -> Result<Vec<PathBuf>, BaselineError> {
        fs::create_dir_all(&self.diff_dir).map_err(|e| io_err("creating", &self.diff_dir, e))?;
        let actual_path = self.diff_dir.join(format!("{name}.actual.png"));
        write_atomic(&actual_path, actual_png)?;
        let mut paths = vec![actual_path];
        if let Some(diff) = baseline.and_then(|b| diff_image(b, actual)) {
            let diff_path = self.diff_dir.join(format!("{name}.diff.png"));
            write_atomic(&diff_path, &png::encode(&diff))?;
            paths.push(diff_path);
        }
        Ok(paths)
    }

    /// Deletes every sidecar whose PNG no longer exists (a bless only).
    fn remove_orphans(&self) -> Result<Vec<PathBuf>, BaselineError> {
        let mut removed = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|e| io_err("listing", &self.dir, e))? {
            let entry = entry.map_err(|e| io_err("listing", &self.dir, e))?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "chrome")
                && !path.with_extension("png").is_file()
            {
                fs::remove_file(&path).map_err(|e| io_err("removing", &path, e))?;
                removed.push(path);
            }
        }
        Ok(removed)
    }

    /// The consistency of the directory against `used` (see [`audit`]).
    ///
    /// # Errors
    ///
    /// [`BaselineError::Audit`].
    pub fn audit(&self, used: &[String]) -> Result<(), BaselineError> {
        audit(&self.dir, used)
    }
}

/// Lists `dir` and fails on a `.png` no test names, a `.chrome` without its `.png`, a `.png` without its
/// `.chrome`, a name a test uses that has no file, and any other entry (a renamed test cannot leave stale
/// baselines or sidecars behind, ADR 0011 section 6).
///
/// # Errors
///
/// [`BaselineError::Audit`] listing every problem, or [`BaselineError::Io`].
pub fn audit(dir: &Path, used: &[String]) -> Result<(), BaselineError> {
    let mut pngs = BTreeSet::new();
    let mut sidecars = BTreeSet::new();
    let mut problems = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| io_err("listing", dir, e))? {
        let entry = entry.map_err(|e| io_err("listing", dir, e))?;
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let is_file = entry
            .file_type()
            .map_err(|e| io_err("inspecting", &entry.path(), e))?
            .is_file();
        match file_name.rsplit_once('.') {
            Some((stem, "png")) if is_file => {
                pngs.insert(stem.to_owned());
            }
            Some((stem, "chrome")) if is_file => {
                sidecars.insert(stem.to_owned());
            }
            _ => problems.push(format!(
                "{} is not a baseline or a sidecar",
                escape_controls(&file_name)
            )),
        }
    }
    let used: BTreeSet<&String> = used.iter().collect();
    for stem in &pngs {
        if !used.contains(stem) {
            problems.push(format!("{stem}.png is used by no test"));
        }
        if !sidecars.contains(stem) {
            problems.push(format!("{stem}.png has no {stem}.chrome"));
        }
    }
    for stem in &sidecars {
        if !pngs.contains(stem) {
            problems.push(format!("{stem}.chrome has no {stem}.png"));
        }
    }
    for name in used {
        if !pngs.contains(name) {
            problems.push(format!("{name}.png is named by a test and does not exist"));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(BaselineError::Audit { problems })
    }
}

#[cfg(test)]
#[path = "baseline_tests.rs"]
mod tests;
