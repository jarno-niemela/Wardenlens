//! The few `/proc` reads the harness needs: a process start time (liveness of a `harness.pid` entry),
//! a command line (the runtime exact check) and the scan for processes that name a directory (teardown).

use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

/// The most of one `cmdline` that is read (SEC-2): Chrome's own is about 2 KiB.
pub(crate) const CMDLINE_CAP: u64 = 256 * 1024;
const STAT_CAP: u64 = 16 * 1024;

/// Field 22 of `/proc/<pid>/stat` (`starttime`), parsed after the **last** `)` so that a command name
/// holding spaces or parentheses cannot shift the fields.
pub(crate) fn parse_start_time(stat: &str) -> Option<u64> {
    let (_, after_comm) = stat.rsplit_once(')')?;
    // `after_comm` starts at field 3 (state); field 22 is therefore the 20th entry.
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

/// The start time of `pid`.
///
/// # Errors
///
/// `NotFound` when the process does not exist; `InvalidData` when its stat line cannot be parsed; any
/// other OS error as it came.
pub(crate) fn start_time(pid: u32) -> io::Result<u64> {
    let mut text = String::new();
    std::fs::File::open(format!("/proc/{pid}/stat"))?
        .take(STAT_CAP)
        .read_to_string(&mut text)?;
    parse_start_time(&text)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unparsable /proc stat line"))
}

/// The raw `cmdline` of `pid`, at most `cap` bytes.
pub(crate) fn read_cmdline_capped(pid: u32, cap: u64) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/cmdline"))?
        .take(cap)
        .read_to_end(&mut out)?;
    Ok(out)
}

/// The first answer of `read` that is not empty, asked every `poll` for at most `guard`; the empty one after that.
///
/// A new process runs before the kernel has noted where its arguments are, and `cmdline` is empty until then (#991). That of
/// a process that has ended stays empty: the caller has to take it for a wrong one.
///
/// # Errors
///
/// The error of `read`.
pub(crate) async fn read_when_started(
    mut read: impl FnMut() -> io::Result<Vec<u8>>,
    guard: Duration,
    poll: Duration,
) -> io::Result<Vec<u8>> {
    let begin = tokio::time::Instant::now();
    loop {
        let raw = read()?;
        if !raw.is_empty() || begin.elapsed() >= guard {
            return Ok(raw);
        }
        tokio::time::sleep(poll).await;
    }
}

/// Splits a `cmdline` on NUL and drops the final empty element the trailing NUL produces.
pub(crate) fn split_cmdline(raw: &[u8]) -> Vec<&[u8]> {
    let mut parts: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    if parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    parts
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Every pid of ours whose command line names `dir`. A process that vanishes while it is read, or whose command
/// line is not readable (another user's), is skipped: it cannot be named in a way we could act on.
///
/// # Errors
///
/// The OS error of listing `/proc` itself.
pub(crate) fn pids_naming(dir: &Path) -> io::Result<Vec<u32>> {
    pids_naming_in(Path::new("/proc"), dir, rustix::process::geteuid().as_raw())
}

/// [`pids_naming`] over `proc_root`, counting only processes whose `/proc/<pid>` is owned by `uid`: a
/// process of another user is not ours to wait for, and a hostile one could otherwise hold the scan
/// open by naming the directory in its command line.
fn pids_naming_in(proc_root: &Path, dir: &Path, uid: u32) -> io::Result<Vec<u32>> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let needle = dir.as_os_str().as_bytes();
    let mut found = Vec::new();
    for entry in std::fs::read_dir(proc_root)? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        match entry.metadata() {
            Ok(meta) if meta.uid() == uid => {}
            // Another user's, or gone while it was listed.
            Ok(_) | Err(_) => continue,
        }
        let mut raw = Vec::new();
        let read = std::fs::File::open(entry.path().join("cmdline"))
            .and_then(|f| f.take(CMDLINE_CAP).read_to_end(&mut raw));
        match read {
            Ok(_) if contains(&raw, needle) => found.push(pid),
            Ok(_) => {}
            // Gone, or not ours to read: not a process we could be waiting on.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) => {}
            Err(e) if e.raw_os_error() == Some(3) => {} // ESRCH: exited between listing and reading
            Err(e) => return Err(e),
        }
    }
    found.sort_unstable();
    Ok(found)
}

/// Polls [`pids_naming`] every `poll` until no process names `dir` or `guard` expires.
/// Returns the pids still naming it at the end (empty when clear).
///
/// The loop lives here, in the library, as a bounded guard loop (ADR 0011 section 2): a test never waits
/// for time to pass.
///
/// # Errors
///
/// The OS error of listing `/proc`.
pub(crate) async fn wait_until_unnamed(
    dir: &Path,
    guard: Duration,
    poll: Duration,
) -> io::Result<Vec<u32>> {
    poll_until_clear(|| pids_naming(dir), guard, poll).await
}

/// The bounded loop behind [`wait_until_unnamed`], with the scan injected so a test can script it.
async fn poll_until_clear(
    mut scan: impl FnMut() -> io::Result<Vec<u32>>,
    guard: Duration,
    poll: Duration,
) -> io::Result<Vec<u32>> {
    let mut survivors = scan()?;
    if survivors.is_empty() {
        return Ok(survivors);
    }
    // `survivors` lives outside the timed future so an expiry still reports who was left.
    let timed = tokio::time::timeout(guard, async {
        loop {
            tokio::time::sleep(poll).await;
            survivors = scan()?;
            if survivors.is_empty() {
                return Ok::<(), io::Error>(());
            }
        }
    })
    .await;
    match timed {
        Ok(Ok(())) => Ok(Vec::new()),
        Ok(Err(e)) => Err(e),
        Err(_elapsed) => Ok(survivors),
    }
}

#[cfg(test)]
#[path = "procfs_tests.rs"]
mod tests;
