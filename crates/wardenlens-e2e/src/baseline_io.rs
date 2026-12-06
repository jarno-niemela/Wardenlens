//! The file reads and writes of the baseline store (ADR 0011 section 6), split from [`crate::baseline`].
//!
//! Every open of a path in the baselines or the diff directory is hostile-safe (defect pattern P3): a read
//! opens without blocking and insists on a regular file (a FIFO planted where a baseline belongs fails
//! instead of hanging the run), a write creates its temporary file exclusively and without following a
//! symlink (a link planted at the predictable temporary name is removed, never written through).

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::OFlags;

use crate::baseline::BaselineError;

pub(crate) fn io_err(what: &'static str, path: &Path, source: io::Error) -> BaselineError {
    BaselineError::Io {
        what,
        path: path.to_owned(),
        source,
    }
}

/// An `open(2)` flag as the `i32` that `custom_flags` takes (the flags used here are small constants).
fn flag(flags: OFlags) -> i32 {
    i32::try_from(flags.bits()).unwrap_or(0)
}

/// Reads `path` bounded by `max`; `None` when it does not exist.
///
/// The file is opened with `O_NONBLOCK` (a FIFO with no writer then opens at once) and must be a regular file.
pub(crate) fn read_bounded(path: &Path, max: u64) -> Result<Option<Vec<u8>>, BaselineError> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(flag(OFlags::NONBLOCK))
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err("reading", path, e)),
    };
    let meta = file.metadata().map_err(|e| io_err("inspecting", path, e))?;
    if !meta.is_file() {
        return Err(BaselineError::NotRegular {
            path: path.to_owned(),
        });
    }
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

/// Creates `tmp` that did not exist: `O_EXCL` fails on any existing entry, a symlink included, and
/// `O_NOFOLLOW` says so a second time.
fn create_new(tmp: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(flag(OFlags::NOFOLLOW))
        .open(tmp)
}

/// Writes `bytes` to `path` by a temporary file in the same directory and a rename.
///
/// A leftover entry at the temporary name (a crashed run's file, or a planted symlink) is unlinked (the link
/// itself, never its target) and the creation tried once more; a second failure is the error.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), BaselineError> {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let tmp: PathBuf = path.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = match create_new(&tmp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                fs::remove_file(&tmp)?;
                create_new(&tmp)?
            }
            other => other?,
        };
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
