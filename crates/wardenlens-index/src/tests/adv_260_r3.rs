//! Adversary round 3 for #260: the read-only open's new locked-probe branch (`-wal` and `-shm`
//! both present, `-wal` not usable) claims "both sidecars exist, so the probe creates no file",
//! and the `Fingerprint` claims to catch a change of the files under a judgement.

use std::os::unix::fs::FileExt;

use wardenlens_core::storage::{SegmentIndex, Tier};

use super::*;
use crate::error::IndexError;
use crate::open::Stage;

fn sidecar(f: &Fixture, suffix: &str) -> std::path::PathBuf {
    let mut n = f.path.as_os_str().to_owned();
    n.push(suffix);
    n.into()
}

/// An index with a live connection whose `-wal` is empty (truncated by a checkpoint) and whose
/// `-shm` exists: the state that selects the new branch of `readonly::judge`.
fn live_with_empty_wal() -> (Fixture, rusqlite::Connection) {
    let (f, mut idx) = open_new();
    for k in 0..40 {
        idx.insert(&rec("c", BASE + k * 10_000, 1000, 10, 1), Tier::Hot)
            .unwrap();
    }
    drop(idx);
    // Another process's connection (not registered in this process): it reads, which creates
    // an empty `-wal` and the `-shm`, and stays open.
    let raw = rusqlite::Connection::open(&f.path).unwrap();
    let _: i64 = raw
        .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))
        .unwrap();
    assert_eq!(std::fs::metadata(sidecar(&f, "-wal")).unwrap().len(), 0);
    assert!(sidecar(&f, "-shm").exists());
    (f, raw)
}

/// The live connection closes (last close: checkpoint, delete `-wal` and `-shm`) between the
/// read of the sidecars and the judgement: the new branch of `readonly::judge` then opens the
/// locked probe with no sidecar present, and SQLite creates both. The read-only open promises
/// "creates no file" (readonly.rs module doc) and the branch's comment says "both sidecars exist,
/// so the probe creates no file". Fails at aff1c5e: `-wal` and `-shm` are left behind.
#[test]
fn read_only_open_creates_no_sidecar_when_the_live_connection_closes_before_the_probe() {
    let (f, raw) = live_with_empty_wal();
    let mut idx = Some(raw);
    let (wal, shm) = (sidecar(&f, "-wal"), sidecar(&f, "-shm"));
    let mut gone = false;
    let ro = crate::readonly::open_read_only_hooked(
        &f.path,
        crate::migrate::MIGRATIONS,
        || {},
        || {},
        &mut |stage| {
            if stage == Stage::AfterRead(0) {
                drop(idx.take());
                gone = !wal.exists() && !shm.exists();
            }
        },
    );
    assert!(
        gone,
        "the last close removed both sidecars before the judgement"
    );
    let main = std::fs::read(&f.path).unwrap();
    let opened = ro.is_ok();
    drop(ro);
    assert_eq!(std::fs::read(&f.path).unwrap(), main);
    let after = snapshot(f.dir.path());
    // What is left is harmless to the next read-write open (checked before the assertion that
    // fails, so the severity is known).
    drop(Index::open(&f.path).unwrap());
    assert_eq!(
        after.keys().cloned().collect::<Vec<_>>(),
        vec!["index.db".to_owned()],
        "read-only open (ok = {opened}) left sidecars it created"
    );
}

/// Stable damage next to an idle live connection (the new locked-probe branch): still reported,
/// after the confirmations, and nothing is modified.
#[test]
fn stable_damage_next_to_an_idle_live_connection_is_reported_through_the_locked_probe() {
    let (f, raw) = live_with_empty_wal();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&f.path)
        .unwrap();
    file.write_all_at(&[0xff; 64], 8192).unwrap();
    drop(file);
    let main = std::fs::read(&f.path).unwrap();
    let err = Index::open_read_only(&f.path).map(drop).unwrap_err();
    assert!(
        matches!(err, IndexError::Damaged)
            || matches!(err, IndexError::Sqlite { .. }) && !err.is_transient(),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&f.path).unwrap(), main);
    assert_eq!(std::fs::metadata(sidecar(&f, "-wal")).unwrap().len(), 0);
    drop(raw);
}

/// In WAL mode SQLite does not maintain the main header's change counter (bytes 24..28) per
/// commit: a commit plus a checkpoint leaves it unchanged, so the `Fingerprint` rests on the
/// times, lengths and identities alone and the counter is no evidence of a commit (#260). Pins
/// the observed SQLite behaviour; if SQLite ever changes it, the counter becomes extra evidence
/// and this test is simply updated.
#[test]
fn the_wal_mode_change_counter_does_not_move_with_a_checkpointed_commit() {
    let (f, mut idx) = open_new();
    let raw = rusqlite::Connection::open(&f.path).unwrap();
    raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let read = || {
        let b = std::fs::read(&f.path).unwrap();
        [b[24], b[25], b[26], b[27]]
    };
    let before = read();
    idx.insert(&rec("c", BASE, 1000, 10, 1), Tier::Hot).unwrap();
    raw.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    assert_eq!(before, read(), "the change counter moved: SQLite changed");
}
