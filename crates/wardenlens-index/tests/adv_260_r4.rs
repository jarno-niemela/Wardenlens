//! Adversary round 4 for #260: the read-only open's locked-probe branch next to leftover or
//! odd sidecars, and the change-counter pin.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "adversarial test: a failed setup step is a test failure"
)]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::large_stack_arrays,
    reason = "test: small bounded row keys and a fixed 32 KiB garbage -shm"
)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use wardenlens_core::camera::CameraId;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{Index, IndexError};

const BASE: i64 = 1_700_000_000_000;

fn private_dir() -> tempfile::TempDir {
    let d = tempfile::Builder::new()
        .prefix("adv260r4-")
        .tempdir()
        .unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    d
}

fn side(path: &Path, s: &str) -> PathBuf {
    let mut n = path.as_os_str().to_owned();
    n.push(s);
    n.into()
}

fn write_private(p: &Path, bytes: &[u8]) {
    std::fs::write(p, bytes).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

fn closed_index(rows: i64) -> (tempfile::TempDir, PathBuf) {
    let d = private_dir();
    let path = d.path().join("index.db");
    let mut idx = Index::open(&path).unwrap();
    let cam = CameraId::new("c").unwrap();
    for k in 0..rows {
        let rec = SegmentRecord::new(
            cam.clone(),
            UnixMs::new(BASE + k * 10_000).unwrap(),
            1000,
            10,
            1,
        );
        idx.insert(&rec, Tier::Hot).unwrap();
    }
    drop(idx);
    assert!(!side(&path, "-wal").exists());
    (d, path)
}

/// Leftover empty `-wal` and `-shm` with no live connection (what the documented residual
/// instant, or a killed process, leaves): the read-only open must still open the index, report
/// no damage, and never write the main file or the `-wal`; the next opens of both kinds work.
/// (SQLite initialises the empty `-shm` to 32 KiB here: derived state, reported as minor.)
#[test]
fn read_only_open_with_leftover_empty_sidecars_opens_and_writes_nothing_durable() {
    let (d, path) = closed_index(20);
    write_private(&side(&path, "-wal"), b"");
    write_private(&side(&path, "-shm"), b"");
    let before = snapshot(d.path());
    let ro = Index::open_read_only(&path);
    let opened = ro.as_ref().map(|_| ()).map_err(|e| format!("{e:?} :: {e}"));
    drop(ro);
    let after = snapshot(d.path());
    assert!(opened.is_ok(), "{opened:?}");
    assert_eq!(before.get("index.db"), after.get("index.db"));
    assert_eq!(before.get("index.db-wal"), after.get("index.db-wal"));
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    drop(Index::open_read_only(&path).unwrap());
    drop(Index::open(&path).unwrap());
    drop(Index::open_read_only(&path).unwrap());
}

/// The same with a read-only (0400) `-shm`: not insecure, so it must open as it did before the
/// locked-probe branch existed (immutable read), and never be called damaged.
#[test]
fn read_only_open_with_leftover_readonly_shm_is_not_damage() {
    let (_d, path) = closed_index(20);
    write_private(&side(&path, "-wal"), b"");
    write_private(&side(&path, "-shm"), b"");
    std::fs::set_permissions(side(&path, "-shm"), std::fs::Permissions::from_mode(0o400)).unwrap();
    let r = Index::open_read_only(&path).map(drop);
    if let Err(e) = &r {
        assert!(
            !e.to_string().contains("damaged"),
            "a read-only -shm reported as damage: {e:?} :: {e}"
        );
    }
    assert!(r.is_ok(), "{r:?}");
}

/// A stale non-empty `-shm` (garbage, as a crash can leave) next to an empty `-wal`: a sound
/// index, so the read-only open must open it, not call it damaged.
#[test]
fn read_only_open_with_a_stale_garbage_shm_is_not_damage() {
    let (_d, path) = closed_index(20);
    write_private(&side(&path, "-wal"), b"");
    write_private(&side(&path, "-shm"), &[0xa5; 32 * 1024]);
    let r = Index::open_read_only(&path).map(drop);
    if let Err(e) = &r {
        assert!(!e.to_string().contains("damaged"), "{e:?} :: {e}");
    }
    assert!(r.is_ok(), "{r:?}");
}

/// A zero-filled (torn) non-empty `-wal` plus a `-shm`: also not usable, so the new branch; a
/// sound index must open.
#[test]
fn read_only_open_with_a_torn_wal_and_shm_opens() {
    let (_d, path) = closed_index(20);
    write_private(&side(&path, "-wal"), &[0u8; 4096]);
    write_private(&side(&path, "-shm"), b"");
    let r = Index::open_read_only(&path).map(drop);
    assert!(r.is_ok(), "{r:?}");
}

/// Stable damage with leftover empty sidecars: `Damaged` through the probe, never a transient.
#[test]
fn read_only_open_with_leftover_sidecars_reports_stable_damage() {
    use std::os::unix::fs::FileExt;
    let (_d, path) = closed_index(200);
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.write_all_at(&[0xff; 64], 8192).unwrap();
    drop(f);
    write_private(&side(&path, "-wal"), b"");
    write_private(&side(&path, "-shm"), b"");
    let e = Index::open_read_only(&path).map(drop).unwrap_err();
    assert!(!e.is_transient(), "{e:?}");
    assert!(
        matches!(e, IndexError::Damaged | IndexError::Sqlite { .. }),
        "{e:?}"
    );
}

/// The other side of the round-4 pin (`the_wal_mode_change_counter_does_not_move_with_a_checkpointed_commit`):
/// a WAL-mode commit that grows the file rewrites page 1 (the in-header page count), and SQLite's
/// pager stamps the change counter whenever page 1 goes to the `-wal`. So the counter does move
/// with some checkpointed commits, just not with every one.
#[test]
fn the_wal_mode_change_counter_moves_with_a_growing_checkpointed_commit() {
    let d = private_dir();
    let path = d.path().join("index.db");
    let mut idx = Index::open(&path).unwrap();
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let read = || {
        let b = std::fs::read(&path).unwrap();
        ([b[24], b[25], b[26], b[27]], b.len())
    };
    let before = read();
    let cam = CameraId::new("g").unwrap();
    for k in 0..500 {
        let rec = SegmentRecord::new(
            cam.clone(),
            UnixMs::new(BASE + k * 10_000).unwrap(),
            1000,
            10,
            1,
        );
        idx.insert(&rec, Tier::Hot).unwrap();
    }
    raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let after = read();
    assert!(after.1 > before.1, "the file grew: {before:?} {after:?}");
    assert_ne!(
        after.0, before.0,
        "the change counter moved: {before:?} {after:?}"
    );
}
