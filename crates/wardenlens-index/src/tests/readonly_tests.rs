//! `Index::open_read_only` (#163): it writes nothing, and refuses what the read-write open refuses.

use std::num::NonZeroU16;

use wardenlens_core::camera::{CameraId, ModelRef, RtspPath, StreamSet};
use wardenlens_core::time::UnixMs;

use super::*;
use crate::cameras::CameraRecord;
use crate::error::IndexError;
use crate::migrate::MIGRATIONS;

/// The bytes of a `-wal` and of its `-shm`.
type WalAndShm = (Vec<u8>, Vec<u8>);

fn record(id: &str) -> CameraRecord {
    CameraRecord::new(
        CameraId::new(id).unwrap(),
        ModelRef::new("acme", "c1").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new("/s").unwrap(), None),
    )
}

/// An index with one camera, closed (so no sidecar is left).
fn with_camera() -> Fixture {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    idx.upsert_camera(&record("cam-1"), &[], UnixMs::new(BASE).unwrap())
        .unwrap();
    drop(idx);
    f
}

#[test]
fn it_reads_the_cameras_and_leaves_the_directory_byte_identical() {
    let f = with_camera();
    let before = snapshot(f.dir.path());
    let ro = Index::open_read_only(&f.path).unwrap();
    let got = ro
        .get_camera(&CameraId::new("cam-1").unwrap(), &[])
        .unwrap()
        .unwrap();
    assert_eq!(got.record().id().as_str(), "cam-1");
    assert!(
        ro.get_camera(&CameraId::new("cam-2").unwrap(), &[])
            .unwrap()
            .is_none()
    );
    assert_eq!(ro.list_cameras(&[]).unwrap().len(), 1);
    drop(ro);
    assert_eq!(snapshot(f.dir.path()), before);
}

#[test]
fn a_missing_file_is_not_found_and_nothing_is_created() {
    let f = fixture();
    let err = Index::open_read_only(&f.path).unwrap_err();
    assert!(
        matches!(&err, IndexError::Fs(e) if e.is_not_found()),
        "{err:?}"
    );
    assert!(snapshot(f.dir.path()).is_empty());
}

#[test]
fn a_zero_length_file_is_reported_not_formatted() {
    let f = fixture();
    std::fs::write(&f.path, b"").unwrap();
    chmod(&f.path, 0o600);
    let before = snapshot(f.dir.path());
    let err = Index::open_read_only(&f.path).unwrap_err();
    assert!(matches!(err, IndexError::Uninitialised), "{err:?}");
    assert_eq!(snapshot(f.dir.path()), before);
}

#[test]
fn an_older_schema_is_reported_not_migrated() {
    let f = fixture();
    let older = &MIGRATIONS[..MIGRATIONS.len() - 1];
    drop(Index::open_with(&f.path, older, || {}).unwrap());
    let before = snapshot(f.dir.path());
    let err = Index::open_read_only(&f.path).unwrap_err();
    assert!(matches!(err, IndexError::NeedsMigration), "{err:?}");
    assert_eq!(snapshot(f.dir.path()), before, "the file was migrated");
    // The real open then migrates it.
    drop(Index::open(&f.path).unwrap());
    assert_ne!(snapshot(f.dir.path()), before);
    Index::open_read_only(&f.path).unwrap();
}

#[test]
fn a_file_that_is_not_an_index_is_refused_like_the_real_open() {
    let f = fixture();
    std::fs::write(
        &f.path,
        b"this is not a database at all, but it is long enough",
    )
    .unwrap();
    chmod(&f.path, 0o600);
    let before = snapshot(f.dir.path());
    let ro = Index::open_read_only(&f.path).unwrap_err();
    assert!(matches!(ro, IndexError::NotAnIndex), "{ro:?}");
    assert_eq!(snapshot(f.dir.path()), before);
}

/// Every sidecar state the real open refuses is refused the same way, with nothing written.
#[test]
fn sidecars_are_refused_exactly_as_the_real_open_refuses_them() {
    type Setup = fn(&Fixture);
    let cases: [(&str, Setup); 5] = [
        ("garbage -wal", |f| {
            let p = format!("{}-wal", f.path.display());
            std::fs::write(&p, [7u8; 64]).unwrap();
            chmod(std::path::Path::new(&p), 0o600);
        }),
        ("empty -journal", |f| {
            let p = format!("{}-journal", f.path.display());
            std::fs::write(&p, b"").unwrap();
            chmod(std::path::Path::new(&p), 0o600);
        }),
        ("non-empty -journal", |f| {
            let p = format!("{}-journal", f.path.display());
            std::fs::write(&p, [1u8; 32]).unwrap();
            chmod(std::path::Path::new(&p), 0o600);
        }),
        ("-wal readable by others", |f| {
            let p = format!("{}-wal", f.path.display());
            std::fs::write(&p, b"").unwrap();
            chmod(std::path::Path::new(&p), 0o644);
        }),
        ("-shm that is a directory", |f| {
            std::fs::create_dir(format!("{}-shm", f.path.display())).unwrap();
        }),
    ];
    for (name, setup) in cases {
        let f = with_camera();
        setup(&f);
        let before = snapshot(f.dir.path());
        let ro = Index::open_read_only(&f.path).unwrap_err();
        assert_eq!(
            snapshot(f.dir.path()),
            before,
            "{name}: the read-only open wrote"
        );
        let rw = Index::open(&f.path).unwrap_err();
        assert_eq!(
            std::mem::discriminant(&ro),
            std::mem::discriminant(&rw),
            "{name}: read-only {ro:?}, read-write {rw:?}"
        );
        assert_eq!(ro.to_string(), rw.to_string(), "{name}");
    }
}

#[test]
fn a_sidecar_with_no_main_file_is_the_stray_sidecar_refusal_and_nothing_is_created() {
    let f = fixture();
    let p = format!("{}-wal", f.path.display());
    std::fs::write(&p, b"not a wal").unwrap();
    chmod(std::path::Path::new(&p), 0o600);
    let before = snapshot(f.dir.path());
    let ro = Index::open_read_only(&f.path).unwrap_err();
    assert!(
        matches!(ro, IndexError::StraySidecar { suffix: "-wal" }),
        "{ro:?}"
    );
    assert_eq!(snapshot(f.dir.path()), before);
    let rw = Index::open(&f.path).unwrap_err();
    assert_eq!(ro.to_string(), rw.to_string());
}

#[test]
fn a_file_this_process_has_open_is_refused_and_the_first_handle_is_untouched() {
    let f = with_camera();
    let first = Index::open(&f.path).unwrap();
    let err = Index::open_read_only(&f.path).unwrap_err();
    assert!(matches!(err, IndexError::AlreadyOpenInProcess), "{err:?}");
    assert_eq!(first.list_cameras(&[]).unwrap().len(), 1);
}

#[test]
fn a_symlinked_index_is_refused() {
    let f = with_camera();
    let link = f.dir.path().join("link.db");
    std::os::unix::fs::symlink(&f.path, &link).unwrap();
    let err = Index::open_read_only(&link).unwrap_err();
    assert!(matches!(err, IndexError::Fs(_)), "{err:?}");
}

#[test]
fn a_newer_schema_is_refused_untouched() {
    let f = with_camera();
    raw(&f.path)
        .pragma_update(None, "user_version", 99)
        .unwrap();
    let before = snapshot(f.dir.path());
    let err = Index::open_read_only(&f.path).unwrap_err();
    assert!(matches!(err, IndexError::SchemaTooNew { .. }), "{err:?}");
    assert_eq!(snapshot(f.dir.path()), before);
}

/// A live writer (its `-wal` holds the row, its `-shm` exists): the reader sees the row, and the
/// main file and the `-wal` are untouched. Without the `-shm` (a crash) it reports `NeedsRecovery`
/// and writes nothing, not even the `-shm`.
#[test]
fn a_wal_is_read_when_its_shm_exists_and_reported_when_it_does_not() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    idx.upsert_camera(&record("cam-1"), &[], UnixMs::new(BASE).unwrap())
        .unwrap();
    let live = idx.into_foreign();
    let wal = format!("{}-wal", f.path.display());
    assert!(
        std::fs::metadata(&wal).unwrap().len() > 0,
        "the row is in the -wal"
    );
    let before = snapshot(f.dir.path());
    let ro = Index::open_read_only(&f.path).unwrap();
    assert_eq!(ro.list_cameras(&[]).unwrap().len(), 1);
    drop(ro);
    let after = snapshot(f.dir.path());
    for name in ["index.db", "index.db-wal"] {
        assert_eq!(after[name], before[name], "{name} changed");
    }
    // A crash leaves the -wal and no -shm: a copy of the two files is that state.
    let g = fixture();
    for name in ["index.db", "index.db-wal"] {
        let to = g.dir.path().join(name);
        std::fs::copy(f.dir.path().join(name), &to).unwrap();
        chmod(&to, 0o600);
    }
    let before = snapshot(g.dir.path());
    let err = Index::open_read_only(&g.path).unwrap_err();
    assert!(matches!(err, IndexError::NeedsRecovery), "{err:?}");
    assert_eq!(snapshot(g.dir.path()), before);
    drop(live);
}

/// A `-wal` that is not this index's, with a `-shm` (so the reader replays it): the reader must
/// run the same verdict as the real open and refuse the same way, leaving the main file and the
/// `-wal` untouched. Deleting the `wal_verdict` call of the reader fails this test.
#[test]
fn a_foreign_wal_with_a_shm_is_refused_like_the_real_open() {
    // (name, the `-wal` and `-shm` bytes placed next to this index's main file)
    let other_index = || {
        // Another index of ours, with its own row, copied while it is open (a crash's state).
        let g = fixture();
        let mut idx = Index::open(&g.path).unwrap();
        idx.upsert_camera(&record("cam-9"), &[], UnixMs::new(BASE).unwrap())
            .unwrap();
        let wal = std::fs::read(format!("{}-wal", g.path.display())).unwrap();
        let shm = std::fs::read(format!("{}-shm", g.path.display())).unwrap();
        drop(idx);
        (wal, shm)
    };
    let cases: [(&str, WalAndShm); 2] = [
        ("a -wal of another index of ours", other_index()),
        (
            "a -wal that replays into a foreign schema",
            super::matrix_tests::foreign_wal(),
        ),
    ];
    for (name, (wal, shm)) in cases {
        let f = with_camera();
        for (suffix, bytes) in [("-wal", wal), ("-shm", shm)] {
            let p = std::path::PathBuf::from(format!("{}{suffix}", f.path.display()));
            std::fs::write(&p, bytes).unwrap();
            chmod(&p, 0o600);
        }
        let before = snapshot(f.dir.path());
        let ro = Index::open_read_only(&f.path).unwrap_err();
        let after = snapshot(f.dir.path());
        for n in ["index.db", "index.db-wal"] {
            assert_eq!(after[n], before[n], "{name}: {n} changed");
        }
        assert!(matches!(ro, IndexError::ForeignWal), "{name}: {ro:?}");
        let rw = Index::open(&f.path).unwrap_err();
        assert_eq!(
            std::mem::discriminant(&ro),
            std::mem::discriminant(&rw),
            "{name}: read-only {ro:?}, read-write {rw:?}"
        );
        assert_eq!(ro.to_string(), rw.to_string(), "{name}");
    }
}

/// A hard link made after the registry's check, before the link count is read: refused.
#[test]
fn a_hard_link_made_during_the_open_is_refused() {
    let f = with_camera();
    let link = f.dir.path().join("other-name.db");
    let err = crate::readonly::open_read_only_hooked(
        &f.path,
        MIGRATIONS,
        || std::fs::hard_link(&f.path, &link).unwrap(),
        || {},
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(err, IndexError::HardLinkedIndex), "{err:?}");
}

/// The path swapped for another file while SQLite had it open: refused, not read.
#[test]
fn a_path_swapped_during_the_open_is_refused() {
    let f = with_camera();
    let other = with_camera();
    let swap = f.dir.path().join("swap.db");
    std::fs::copy(&other.path, &swap).unwrap();
    chmod(&swap, 0o600);
    let err = crate::readonly::open_read_only_hooked(
        &f.path,
        MIGRATIONS,
        || {},
        || std::fs::rename(&swap, &f.path).unwrap(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        matches!(
            &err,
            IndexError::Fs(wardenlens_fsutil::FsError::IdentityMismatch)
        ),
        "{err:?}"
    );
}

/// #260 on the read-only open: a torn read of the main file that settles is not damage (the
/// second judgement is sound), and stable damage is still reported after `CONFIRMATIONS`
/// judgements. Fails when the confirmation count is 1.
#[test]
fn a_torn_read_that_settles_is_not_damage_for_the_read_only_open_either() {
    use crate::open::{CONFIRMATIONS, Stage};
    use std::os::unix::fs::FileExt;
    let f = with_camera();
    let good = std::fs::read(&f.path).unwrap();
    let write_at = |at: u64, bytes: &[u8]| {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&f.path)
            .unwrap();
        file.write_all_at(bytes, at).unwrap();
    };
    let mut judged = 0_u32;
    let opened =
        crate::readonly::open_read_only_hooked(&f.path, MIGRATIONS, || {}, || {}, &mut |stage| {
            match stage {
                Stage::BeforeRead(n) => {
                    judged += 1;
                    if n == 1 {
                        write_at(0, &good);
                    }
                }
                Stage::AfterRead(0) => write_at(0, &[0x5a; 100]),
                Stage::AfterRead(_) => {}
            }
        })
        .unwrap_or_else(|e| panic!("a torn read settled but the open said {e:?}"));
    drop(opened);
    assert_eq!(judged, 2, "exactly one repeat");
    assert_eq!(std::fs::read(&f.path).unwrap(), good);
    // Stable damage: reported after exactly `CONFIRMATIONS` judgements.
    write_at(0, &[0x5a; 100]);
    let mut judged = 0_u32;
    let err =
        crate::readonly::open_read_only_hooked(&f.path, MIGRATIONS, || {}, || {}, &mut |stage| {
            if matches!(stage, Stage::BeforeRead(_)) {
                judged += 1;
            }
        })
        .unwrap_err();
    assert!(matches!(err, IndexError::NotAnIndex), "{err:?}");
    assert_eq!(judged, CONFIRMATIONS);
}

// ---- #260: the read-only open judges through the locked probe next to a live connection ------

/// A closed index plus another process's connection kept open after one read: an empty `-wal`
/// and a `-shm` exist, which is the state that selects the locked-probe branch of `judge`.
fn live_with_empty_wal(exclusive: bool) -> (Fixture, rusqlite::Connection) {
    let f = with_camera();
    let raw = raw(&f.path);
    if exclusive {
        // Set before the first read: the connection then keeps the database to itself.
        raw.execute_batch("PRAGMA locking_mode = EXCLUSIVE;")
            .unwrap();
    }
    let _: i64 = raw
        .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))
        .unwrap();
    let side = |s: &str| {
        let mut n = f.path.as_os_str().to_owned();
        n.push(s);
        std::path::PathBuf::from(n)
    };
    assert_eq!(std::fs::metadata(side("-wal")).unwrap().len(), 0);
    if exclusive {
        // An exclusive-mode connection keeps its wal-index in memory and has no `-shm` file;
        // a leftover empty one stands for the file of a writer that has just switched mode.
        assert!(!side("-shm").exists());
        let shm = side("-shm");
        std::fs::write(&shm, b"").unwrap();
        chmod(&shm, 0o600);
    }
    assert!(side("-shm").exists());
    (f, raw)
}

/// (a) It opens, reads, and leaves the directory byte-identical, the `-shm` included, creating
/// no file.
#[test]
fn the_read_only_open_next_to_a_live_connection_creates_no_file() {
    let (f, raw_conn) = live_with_empty_wal(false);
    let before = snapshot(f.dir.path());
    let ro = Index::open_read_only(&f.path).unwrap();
    assert_eq!(ro.list_cameras(&[]).unwrap().len(), 1);
    drop(ro);
    assert_eq!(before, snapshot(f.dir.path()), "the directory changed");
    drop(raw_conn);
}

/// (b) With the other connection holding the database exclusively the answer is `Busy` after the
/// timeout: only a read through SQLite's locks can say so (the immutable read ignores every
/// lock), so this fails if the locked-probe branch of `judge` is removed.
#[test]
fn the_read_only_open_next_to_an_exclusive_connection_is_busy_not_damaged() {
    let (f, raw_conn) = live_with_empty_wal(true);
    let before = snapshot(f.dir.path());
    let err = Index::open_read_only(&f.path).map(drop).unwrap_err();
    assert!(
        matches!(err, IndexError::Busy { .. }),
        "a held lock must be Busy: {err:?}"
    );
    assert!(err.is_transient());
    assert_eq!(before, snapshot(f.dir.path()));
    drop(raw_conn);
}

/// (c) A damaged page is `Damaged`, through the locked probe too.
#[test]
fn a_damaged_page_next_to_a_live_connection_is_damaged_for_the_read_only_open() {
    use std::os::unix::fs::FileExt;
    let (f, raw_conn) = live_with_empty_wal(false);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&f.path)
        .unwrap();
    file.write_all_at(&[0xff; 64], 8192).unwrap();
    drop(file);
    let err = Index::open_read_only(&f.path).map(drop).unwrap_err();
    assert!(matches!(err, IndexError::Damaged), "(c) {err:?}");
    drop(raw_conn);
}
