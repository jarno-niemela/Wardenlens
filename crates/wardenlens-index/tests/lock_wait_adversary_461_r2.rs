//! #461 r2 adversary: the public `Index::open` waits the whole documented [`BUSY_TIMEOUT`] for a
//! held file lock before it reports `Busy`.
//!
//! `stress_175` kills lock-wait cuts only up to the contention its run produces (about 1 s on an
//! idle host); a cut to 1 s..5 s survives it. Here the lock is held for the whole open by a
//! second descriptor of the same file (`flock` locks are per open file description, so this
//! conflicts within one process), so the open must run out its full wait. The real clock is a
//! lower bound on a wait the code itself performs: load can only lengthen it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test: a failed setup step is a test failure"
)]

use std::os::unix::fs::PermissionsExt;
use std::time::Instant;

use wardenlens_index::{BUSY_TIMEOUT, Index, IndexError};

#[test]
fn a_held_file_lock_makes_the_public_open_wait_the_full_busy_timeout() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    drop(Index::open(&path).unwrap());

    let holder = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    holder.try_lock().unwrap();

    let t = Instant::now();
    let Err(err) = Index::open(&path) else {
        panic!("opened while another descriptor held the file lock");
    };
    let waited = t.elapsed();
    assert!(
        matches!(
            err,
            IndexError::Busy {
                op: "lock index file"
            }
        ),
        "{err:?}"
    );
    assert!(
        waited >= BUSY_TIMEOUT,
        "Busy after {waited:?}, before the documented {BUSY_TIMEOUT:?} lock wait ran out"
    );

    holder.unlock().unwrap();
    drop(Index::open(&path).unwrap());
}
