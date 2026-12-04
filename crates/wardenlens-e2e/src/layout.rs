//! The per-browser directory and the start-up cleanup (ADR 0011 section 2, "Profile and temp path").
//!
//! ```text
//! <base>/wl-e2e-<pid>-<random>/   0700, created exclusively
//!     profile/   HOME and --user-data-dir
//!     tmp/       TMPDIR
//!       fontconfig/  the fontconfig cache
//!     fonts.conf FONTCONFIG_FILE (the bundled fonts only, `crate::fonts`)
//!     harness.pid  "<harness pid> <start time>\n"
//! ```

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rustix::fs::{Mode, OFlags};

use crate::error::Error;
use crate::procfs;

/// Every directory the harness makes starts with this; the cleanup considers nothing else.
pub(crate) const DIR_PREFIX: &str = "wl-e2e-";
/// The base is the system temp dir when it is at most this long (ADR 0011: the Unix socket arithmetic).
pub(crate) const MAX_BASE_LEN: usize = 34;
/// The base used when the system temp dir is too long or not UTF-8.
pub(crate) const FALLBACK_BASE: &str = "/tmp";
/// Characters of the random part of a directory name.
pub(crate) const RANDOM_LEN: usize = 8;
/// The kernel's `pid_max` ceiling of 4 194 304 has 7 digits.
pub(crate) const MAX_PID_DIGITS: usize = 7;
/// A directory without a usable `harness.pid` is removed only when older than this.
pub(crate) const STALE_AGE: Duration = Duration::from_hours(1);
/// `harness.pid` is read up to this many bytes.
const PID_FILE_CAP: u64 = 256;

/// The base directory: `temp_dir` when it is valid UTF-8 and at most [`MAX_BASE_LEN`] bytes, else `/tmp`.
pub(crate) fn choose_base(temp_dir: &Path) -> PathBuf {
    match temp_dir.to_str() {
        // A relative or empty temp dir would be resolved against the working directory, which the cap
        // arithmetic cannot bound.
        Some(s) if temp_dir.is_absolute() && s.len() <= MAX_BASE_LEN => temp_dir.to_path_buf(),
        _ => PathBuf::from(FALLBACK_BASE),
    }
}

/// The paths of one browser's directory.
#[derive(Debug, Clone)]
pub(crate) struct BrowserDir {
    /// `<base>/wl-e2e-<pid>-<random>`.
    pub(crate) dir: PathBuf,
    /// `<dir>/profile`: `HOME` and `--user-data-dir`.
    pub(crate) profile: PathBuf,
    /// `<dir>/tmp`: `TMPDIR`.
    pub(crate) tmp: PathBuf,
    /// `<dir>/fonts.conf`: `FONTCONFIG_FILE`.
    pub(crate) fonts_conf: PathBuf,
    /// `<dir>/tmp/fontconfig`: the fontconfig cache, deleted with the directory.
    pub(crate) font_cache: PathBuf,
}

impl BrowserDir {
    /// The paths for a directory `dir`, without touching the disk.
    pub(crate) fn at(dir: PathBuf) -> Self {
        Self {
            profile: dir.join("profile"),
            tmp: dir.join("tmp"),
            fonts_conf: dir.join("fonts.conf"),
            font_cache: dir.join("tmp").join("fontconfig"),
            dir,
        }
    }

    /// Creates `<base>/wl-e2e-<pid>-<random>` exclusively with mode 0700, then `profile/` and `tmp/`
    /// (0700), `fonts.conf` and `harness.pid`.
    ///
    /// # Errors
    ///
    /// [`Error::Layout`] naming the step and path; [`Error::NonUtf8Path`] when `base` is not UTF-8.
    pub(crate) fn create(base: &Path) -> Result<Self, Error> {
        Self::create_with_fonts(base, &crate::fonts::font_dir())
    }

    /// [`BrowserDir::create`] with the font directory named (a test points it at a broken one).
    pub(crate) fn create_with_fonts(base: &Path, fonts: &Path) -> Result<Self, Error> {
        if base.to_str().is_none() {
            return Err(Error::NonUtf8Path(base.to_path_buf()));
        }
        let layout_err = |what, path: &Path| {
            let path = path.to_path_buf();
            move |source| Error::Layout { what, path, source }
        };
        let temp = tempfile::Builder::new()
            .prefix(&format!("{DIR_PREFIX}{}-", std::process::id()))
            .rand_bytes(RANDOM_LEN)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(base)
            .map_err(layout_err("creating the browser directory in", base))?;
        // Taken out of the guard: nothing but the explicit teardown (or the next run's cleanup) removes it.
        let this = Self::at(temp.keep());
        for sub in [&this.profile, &this.tmp, &this.font_cache] {
            DirBuilder::new()
                .mode(0o700)
                .create(sub)
                .map_err(layout_err("creating", sub))?;
        }
        let default_dir = this.profile.join("Default");
        DirBuilder::new()
            .mode(0o700)
            .create(&default_dir)
            .map_err(layout_err("creating", &default_dir))?;
        let prefs = default_dir.join("Preferences");
        fs::write(&prefs, PREFERENCES).map_err(layout_err("writing", &prefs))?;
        for file in crate::fonts::FONT_FILES {
            let font = fonts.join(file);
            fs::metadata(&font).map_err(layout_err("finding the bundled font", &font))?;
        }
        // The path that cannot be text is the one named.
        let Some(fonts_text) = fonts.to_str() else {
            return Err(Error::NonUtf8Path(fonts.to_path_buf()));
        };
        let Some(cache_text) = this.font_cache.to_str() else {
            return Err(Error::NonUtf8Path(this.font_cache.clone()));
        };
        fs::write(
            &this.fonts_conf,
            crate::fonts::fonts_conf(fonts_text, cache_text),
        )
        .map_err(layout_err("writing", &this.fonts_conf))?;
        write_pid_file(&this.dir).map_err(layout_err("writing harness.pid in", &this.dir))?;
        Ok(this)
    }

    /// Removes the directory tree. A directory that is already gone is success.
    pub(crate) fn remove(&self) -> io::Result<()> {
        match fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

/// The profile's preferences, written before Chrome starts: **`net.network_prediction_options` 2 is "never
/// preconnect, prefetch or resolve ahead"** (the "Preload pages" setting off). A `<link rel=preconnect>`
/// to another loopback port is invisible to interception, the CSP and the WebSocket log, and Chrome opened
/// the connection (and sent a TLS `ClientHello` to an `https` one) with the default (ADR 0011 M34).
const PREFERENCES: &str = "{\"net\":{\"network_prediction_options\":2}}\n";

/// Writes `harness.pid` (`<pid> <starttime>\n`) through a temporary name and a rename.
fn write_pid_file(dir: &Path) -> io::Result<()> {
    let pid = std::process::id();
    let start = procfs::start_time(pid)?;
    let tmp = dir.join("harness.pid.tmp");
    let mut f = File::create(&tmp)?;
    writeln!(f, "{pid} {start}")?;
    f.sync_all()?;
    fs::rename(&tmp, dir.join("harness.pid"))
}

/// Parses `harness.pid`: exactly two decimal fields.
pub(crate) fn parse_pid_file(text: &str) -> Option<(u32, u64)> {
    let mut parts = text.split_whitespace();
    let pid = parts.next()?.parse().ok()?;
    let start = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((pid, start))
}

/// Whether the process `pid` still has the start time `start`.
///
/// Residual: `/proc` shows only this process's pid namespace. A harness running in another namespace
/// (a container sharing the temp dir) has a pid that is not found here, so its live directory looks dead
/// (`NotFound`) and is removed. Two harnesses are assumed to share one namespace, as they do on the CI
/// host and a developer machine. A process that does not exist is dead; a
/// process whose stat cannot be read for any other reason is treated as live, so the cleanup never
/// removes a directory it could not judge.
pub(crate) fn is_live(pid: u32, start: u64) -> bool {
    match procfs::start_time(pid) {
        Ok(now) => now == start,
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

/// Opens a regular file without following a symlink and without blocking on a FIFO.
fn open_regular(path: &Path) -> io::Result<File> {
    let fd: OwnedFd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let file = File::from(fd);
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

fn read_pid_file(dir: &Path) -> Option<(u32, u64)> {
    let mut text = String::new();
    open_regular(&dir.join("harness.pid"))
        .ok()?
        .take(PID_FILE_CAP)
        .read_to_string(&mut text)
        .ok()?;
    parse_pid_file(&text)
}

/// Whether `name` has one of the two shapes the harness makes: `wl-e2e-<pid>-<suffix>` and
/// `wl-e2e-ver-<pid>-<suffix>`, with a pid of 1 to [`MAX_PID_DIGITS`] digits and a suffix of exactly
/// [`RANDOM_LEN`] ASCII alphanumerics (what `tempfile` makes).
pub(crate) fn is_harness_dir_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(DIR_PREFIX) else {
        return false;
    };
    let rest = rest.strip_prefix("ver-").unwrap_or(rest);
    let Some((digits, suffix)) = rest.split_once('-') else {
        return false;
    };
    (1..=MAX_PID_DIGITS).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
        && suffix.len() == RANDOM_LEN
        && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Removes the directories of dead harnesses from `base`. It considers only entries named `wl-e2e-*`
/// that are directories by `lstat` (a symlink is never followed) and owned by `uid`. An entry whose
/// `harness.pid` names a live process (same start time) is left; a dead one is removed; one with no
/// readable `harness.pid` is removed only when its modification time is older than `max_age`. An entry
/// that cannot be inspected or removed is skipped, never fatal. Returns what it removed.
pub(crate) fn cleanup_stale(
    base: &Path,
    uid: u32,
    now: SystemTime,
    max_age: Duration,
    live: &dyn Fn(u32, u64) -> bool,
) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !is_harness_dir_name(&name.to_string_lossy()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() || meta.uid() != uid {
            continue;
        }
        let remove = match read_pid_file(&path) {
            Some((pid, start)) => !live(pid, start),
            None => meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age > max_age),
        };
        if remove && fs::remove_dir_all(&path).is_ok() {
            removed.push(path);
        }
    }
    removed
}

/// Runs [`cleanup_stale`] on `base` as the current user with the real clock and `/proc`.
pub(crate) fn cleanup_stale_now(base: &Path) -> Vec<PathBuf> {
    let uid = rustix::process::geteuid().as_raw();
    cleanup_stale(base, uid, SystemTime::now(), STALE_AGE, &is_live)
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
