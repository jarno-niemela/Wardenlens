//! Reading this process's POSIX locks from `/proc/locks` without trusting one read (#550).
//!
//! Shared by the integration tests (`mod common`) and the in-crate tests (`#[path]`), so that no
//! test carries its own copy of the parsing and of the reasoning below.
//!
//! One read of `/proc/locks` is **not** a snapshot: the kernel renders the table a page at a time
//! and resumes each page by position, so when any thread or process on the host takes or drops a
//! lock between two pages, a lock that is held all along can be missing from that read. A lock
//! that is not held is never listed for this process and file, so the errors are one-sided:
//!
//! - "held" (`holds_lock`): `true` is always right; `false` is wrong only if every one of
//!   `READS` reads missed a lock that is held (a bounded residual, not a clock: TEST-5).
//! - "the set of lock lines" (`locks_union`, `own_lines_union`): the deduplicated union over
//!   `READS` reads, so a line missed by some reads is still in. It lacks a held line only if every
//!   read missed it.
//!
//! Further facts the reasoning rests on:
//!
//! - Closing a file descriptor releases this process's POSIX locks on that file synchronously, so
//!   after `close` returns no later read lists them. A lock dropped *during* a read can still
//!   appear in that read (the table is rendered a page at a time), so "gone" is asserted only
//!   after the dropping call has returned.
//! - A line with a `->` field is a *blocked waiter* (a thread in `F_SETLKW`), not a hold. It
//!   carries the waiter's pid and file, so it is skipped: it would otherwise read as held.
//! - The file is identified by `major:minor:inode` from `st_dev`/`st_ino`. That is the device the
//!   kernel prints only where `st_dev` is the lock's superblock device; on btrfs subvolumes and
//!   overlayfs the two can differ, and then nothing matches. The tests assert "held" first, so
//!   such a mismatch fails visibly rather than passing silently. tmpfs and ext4 (the temp dir and
//!   the cargo target dir) match.
//!
//! A single `read(2)` into a big buffer is no help: `seq_file` returns about a page per call.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// How many full reads of `/proc/locks` one question takes at most.
pub(crate) const READS: usize = 32;

/// The `major:minor:inode` that `/proc/locks` prints for a file (device in hex, inode decimal).
pub(crate) struct FileId(String);

/// Linux `major(dev)` and `minor(dev)` of a `st_dev`.
fn major_minor(dev: u64) -> (u64, u64) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major, minor)
}

/// The identity of the file at `path`, device and inode.
pub(crate) fn file_id(path: &Path) -> FileId {
    let m = std::fs::metadata(path).unwrap();
    let (major, minor) = major_minor(m.dev());
    FileId(format!("{major:02x}:{minor:02x}:{}", m.ino()))
}

/// The lines of one complete read of `/proc/locks` that are locks of `kind` (`POSIX`, `FLOCK`)
/// of this process (blocked waiters excluded), without the leading lock number (it changes from read to read).
pub(crate) fn own_lines_in_one_read(kind: &str) -> Vec<String> {
    let pid = std::process::id().to_string();
    std::fs::read_to_string("/proc/locks")
        .unwrap()
        .lines()
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.contains(&kind) && f.contains(&pid.as_str()) && !f.contains(&"->")
        })
        .map(|l| {
            l.split_once(':')
                .map_or(l, |(_, rest)| rest)
                .trim()
                .to_owned()
        })
        .collect()
}

/// The deduplicated union of `READS` reads of [`own_lines_in_one_read`] for `kind`.
pub(crate) fn own_lines_union(kind: &str) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for _ in 0..READS {
        all.extend(own_lines_in_one_read(kind));
    }
    all
}

/// The POSIX locks of this process on `id` in one complete read of `/proc/locks`.
pub(crate) fn locks_in_one_read(id: &FileId) -> BTreeSet<String> {
    own_lines_in_one_read("POSIX")
        .into_iter()
        .filter(|l| l.split_whitespace().any(|w| w == id.0))
        .collect()
}

/// The deduplicated union of `READS` reads of [`locks_in_one_read`].
pub(crate) fn locks_union(id: &FileId) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for _ in 0..READS {
        all.extend(locks_in_one_read(id));
    }
    all
}

/// Whether this process holds a POSIX lock on `id`: any of up to `READS` reads lists one.
pub(crate) fn holds_lock(id: &FileId) -> bool {
    (0..READS).any(|_| !locks_in_one_read(id).is_empty())
}
