//! Invariant 1: open. The refusal table is the enumeration of what can sit at the path.

use std::os::unix::fs::symlink;
use std::time::Duration;

use rusqlite::Connection;
use rustix::fs::{CWD, FileType, Mode, mknodat};
use wardenlens_core::storage::{SegmentIndex, Tier};

use super::*;
use crate::error::IndexError;
use crate::open::APPLICATION_ID;

fn pragma_i64(c: &Connection, p: &str) -> i64 {
    c.query_row(&format!("PRAGMA {p}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn fresh_open_sets_and_verifies_every_pragma() {
    let (f, idx) = open_new();
    let mode = std::fs::metadata(&f.path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o600);
    let c = &idx.conn;
    assert_eq!(
        c.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    assert_eq!(pragma_i64(c, "synchronous"), 2);
    assert_eq!(pragma_i64(c, "foreign_keys"), 1);
    assert_eq!(pragma_i64(c, "application_id"), i64::from(APPLICATION_ID));
    assert_eq!(pragma_i64(c, "user_version"), 10);
    assert_eq!(pragma_i64(c, "busy_timeout"), 5000);
    assert_eq!(pragma_i64(c, "journal_size_limit"), 67_108_864);
    // The pragma statements in sql.rs carry these literal values.
    assert!(
        crate::sql::BOOTSTRAP.contains(&format!("PRAGMA application_id = {APPLICATION_ID};")),
        "the bootstrap sets the application id of open.rs"
    );
    assert_eq!(
        crate::sql::SET_JOURNAL_LIMIT,
        format!(
            "PRAGMA journal_size_limit = {}",
            crate::open::JOURNAL_SIZE_LIMIT
        )
    );
}

#[test]
fn application_id_is_in_the_main_file_header_before_wal_data() {
    // The identity check reads the header only, so it must hold with a live -wal.
    let (f, idx) = open_new();
    let head = std::fs::read(&f.path).unwrap();
    assert_eq!(&head[68..72], &APPLICATION_ID.to_be_bytes());
    drop(idx);
}

#[test]
fn reopen_keeps_data_and_works_with_a_live_wal() {
    let (f, mut idx) = open_new();
    let id = idx
        .insert(&rec("cam1", BASE, 1000, 10, 1), Tier::Hot)
        .unwrap();
    // A second handle in this process is refused (#148); another process would find the row in
    // the live -wal, which the stand-in for it keeps.
    let _other = idx.into_foreign();
    let idx2 = Index::open(&f.path).unwrap();
    assert!(idx2.get(id).unwrap().is_some());
}

#[test]
fn reopen_after_close_is_idempotent() {
    let (f, idx) = open_new();
    drop(idx);
    drop(Index::open(&f.path).unwrap());
    drop(Index::open(&f.path).unwrap());
}

fn make_foreign(f: &Fixture, setup: &str, wal: bool) -> Connection {
    let c = raw(&f.path);
    if wal {
        c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0))
            .unwrap();
    }
    c.execute_batch(setup).unwrap();
    chmod(&f.path, 0o600);
    // SQLite made `-wal` and `-shm` with the mode of the day (0644): the content rules are
    // under test here, the mode rule has its own rows.
    for suffix in ["-wal", "-shm"] {
        let mut n = f.path.as_os_str().to_owned();
        n.push(suffix);
        if std::path::Path::new(&n).exists() {
            chmod(std::path::Path::new(&n), 0o600);
        }
    }
    c
}

/// One row of the refusal table: set the path up, then open must fail with the expected error and
/// leave every byte of the directory as it was.
struct Case {
    name: &'static str,
    setup: fn(&Fixture) -> Option<Connection>,
    expect: fn(&IndexError) -> bool,
}

fn write_private(p: &std::path::Path, bytes: &[u8]) {
    std::fs::write(p, bytes).unwrap();
    chmod(p, 0o600);
}

fn sidecar(f: &Fixture, suffix: &str) -> std::path::PathBuf {
    let mut n = f.path.as_os_str().to_owned();
    n.push(suffix);
    n.into()
}

fn own_rollback_db(f: &Fixture) {
    // An index-shaped file that is still in rollback mode (a crash before WAL was switched on).
    let c = raw(&f.path);
    c.execute_batch(&format!(
        "PRAGMA application_id = {APPLICATION_ID}; CREATE TABLE t(x);"
    ))
    .unwrap();
    drop(c);
    chmod(&f.path, 0o600);
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "text file",
            setup: |f| {
                write_private(&f.path, &[b'x'; 300]);
                None
            },
            expect: |e| matches!(e, IndexError::NotAnIndex),
        },
        Case {
            name: "short non-sqlite file",
            setup: |f| {
                write_private(&f.path, b"hi");
                None
            },
            expect: |e| matches!(e, IndexError::NotAnIndex),
        },
        Case {
            name: "magic only, header truncated",
            setup: |f| {
                write_private(&f.path, b"SQLite format 3\0");
                None
            },
            expect: |e| matches!(e, IndexError::NotAnIndex),
        },
        Case {
            name: "foreign rollback db",
            setup: |f| {
                make_foreign(f, "CREATE TABLE t(x);", false);
                None
            },
            expect: |e| matches!(e, IndexError::WrongApplicationId { found: 0 }),
        },
        Case {
            name: "foreign WAL db with live -wal",
            setup: |f| {
                Some(make_foreign(
                    f,
                    "CREATE TABLE t(x); INSERT INTO t VALUES (1);",
                    true,
                ))
            },
            expect: |e| matches!(e, IndexError::WrongApplicationId { found: 0 }),
        },
        Case {
            name: "db with a meta table",
            setup: |f| Some(make_foreign(f, "CREATE TABLE meta(key, value);", true)),
            expect: |e| matches!(e, IndexError::WrongApplicationId { .. }),
        },
        Case {
            name: "other application id",
            setup: |f| {
                make_foreign(f, "PRAGMA application_id = 42; CREATE TABLE t(x);", false);
                None
            },
            expect: |e| matches!(e, IndexError::WrongApplicationId { found: 42 }),
        },
        Case {
            name: "foreign db with a hot journal",
            setup: |f| {
                make_foreign(f, "CREATE TABLE t(x);", false);
                write_private(&sidecar(f, "-journal"), &[7u8; 64]);
                None
            },
            expect: |e| matches!(e, IndexError::WrongApplicationId { .. }),
        },
        Case {
            name: "empty main + -wal",
            setup: |f| {
                write_private(&f.path, b"");
                write_private(&sidecar(f, "-wal"), &[1u8; 40]);
                None
            },
            expect: |e| matches!(e, IndexError::StraySidecar { suffix: "-wal" }),
        },
        Case {
            name: "empty main + -shm",
            setup: |f| {
                write_private(&f.path, b"");
                write_private(&sidecar(f, "-shm"), &[1u8; 40]);
                None
            },
            expect: |e| matches!(e, IndexError::StraySidecar { suffix: "-shm" }),
        },
        Case {
            name: "empty main + -journal",
            setup: |f| {
                write_private(&f.path, b"");
                write_private(&sidecar(f, "-journal"), &[1u8; 40]);
                None
            },
            expect: |e| matches!(e, IndexError::StraySidecar { suffix: "-journal" }),
        },
        Case {
            name: "empty main + zero-length -wal",
            setup: |f| {
                write_private(&f.path, b"");
                write_private(&sidecar(f, "-wal"), b"");
                None
            },
            expect: |e| matches!(e, IndexError::StraySidecar { suffix: "-wal" }),
        },
        Case {
            name: "missing main + -wal (litter-free refusal)",
            setup: |f| {
                write_private(&sidecar(f, "-wal"), &[1u8; 40]);
                None
            },
            expect: |e| matches!(e, IndexError::StraySidecar { suffix: "-wal" }),
        },
        Case {
            name: "own rollback db + non-empty -journal",
            setup: |f| {
                own_rollback_db(f);
                write_private(&sidecar(f, "-journal"), &[9u8; 64]);
                None
            },
            expect: |e| matches!(e, IndexError::PendingJournal),
        },
        Case {
            name: "own rollback db + non-empty -wal",
            setup: |f| {
                own_rollback_db(f);
                write_private(&sidecar(f, "-wal"), &[9u8; 64]);
                None
            },
            expect: |e| matches!(e, IndexError::StraySidecar { suffix: "-wal" }),
        },
        Case {
            name: "-wal is a symlink",
            setup: |f| {
                drop(Index::open(&f.path).unwrap());
                write_private(&f.dir.path().join("t"), b"x");
                symlink(f.dir.path().join("t"), sidecar(f, "-wal")).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::BadSidecar { suffix: "-wal" }),
        },
        Case {
            name: "-shm is a symlink",
            setup: |f| {
                drop(Index::open(&f.path).unwrap());
                write_private(&f.dir.path().join("t"), b"x");
                symlink(f.dir.path().join("t"), sidecar(f, "-shm")).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::BadSidecar { suffix: "-shm" }),
        },
        Case {
            name: "-journal is a symlink",
            setup: |f| {
                drop(Index::open(&f.path).unwrap());
                write_private(&f.dir.path().join("t"), b"x");
                symlink(f.dir.path().join("t"), sidecar(f, "-journal")).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::BadSidecar { suffix: "-journal" }),
        },
        Case {
            name: "-wal is a FIFO",
            setup: |f| {
                drop(Index::open(&f.path).unwrap());
                mknodat(
                    CWD,
                    sidecar(f, "-wal"),
                    FileType::Fifo,
                    Mode::RUSR | Mode::WUSR,
                    0,
                )
                .unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::BadSidecar { suffix: "-wal" }),
        },
        Case {
            name: "-journal is a directory",
            setup: |f| {
                drop(Index::open(&f.path).unwrap());
                std::fs::create_dir(sidecar(f, "-journal")).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::BadSidecar { suffix: "-journal" }),
        },
        Case {
            name: "main is a symlink to a real index",
            setup: |f| {
                let real = f.dir.path().join("real.db");
                drop(Index::open(&real).unwrap());
                symlink(&real, &f.path).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::Fs(_)),
        },
        Case {
            name: "main is a dangling symlink",
            setup: |f| {
                symlink(f.dir.path().join("nowhere"), &f.path).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::Fs(_)),
        },
        Case {
            name: "main is a FIFO",
            setup: |f| {
                mknodat(CWD, &f.path, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::Fs(wardenlens_fsutil::FsError::NotRegular)),
        },
        Case {
            name: "main is a directory",
            setup: |f| {
                std::fs::create_dir(&f.path).unwrap();
                None
            },
            expect: |e| matches!(e, IndexError::Fs(wardenlens_fsutil::FsError::NotRegular)),
        },
        Case {
            name: "main has mode 0644",
            setup: |f| {
                drop(Index::open(&f.path).unwrap());
                chmod(&f.path, 0o644);
                None
            },
            expect: |e| {
                matches!(
                    e,
                    IndexError::Fs(wardenlens_fsutil::FsError::InsecureMode { .. })
                )
            },
        },
    ]
}

#[test]
fn every_refusal_is_typed_and_leaves_the_directory_byte_identical() {
    for case in cases() {
        let f = fixture();
        let _keep = (case.setup)(&f);
        let before = snapshot(f.dir.path());
        let err = Index::open(&f.path).expect_err(case.name);
        assert!((case.expect)(&err), "{}: got {err:?}", case.name);
        assert_eq!(
            before,
            snapshot(f.dir.path()),
            "{}: directory changed",
            case.name
        );
    }
}

#[test]
fn missing_parent_directory_is_a_typed_fs_error() {
    let f = fixture();
    let err = Index::open(&f.dir.path().join("no").join("index.db")).unwrap_err();
    assert!(matches!(err, IndexError::Fs(e) if e.is_not_found()));
}

#[test]
fn path_swapped_to_a_symlink_before_sqlite_opens_is_refused() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    let other = f.dir.path().join("other.db");
    drop(Index::open(&other).unwrap());
    let before = std::fs::read(&other).unwrap();
    let path = f.path.clone();
    let other2 = other.clone();
    let err = Index::open_with(&f.path, crate::migrate::MIGRATIONS, move || {
        std::fs::remove_file(&path).unwrap();
        symlink(&other2, &path).unwrap();
    })
    .unwrap_err();
    assert!(
        matches!(err, IndexError::Sqlite { .. } | IndexError::Fs(_)),
        "{err:?}"
    );
    assert_eq!(before, std::fs::read(&other).unwrap());
}

#[test]
fn file_swapped_for_another_regular_file_is_an_identity_mismatch() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    let path = f.path.clone();
    let err = Index::open_with(&f.path, crate::migrate::MIGRATIONS, move || {
        // The old inode stays alive through our descriptor, so the new file has another inode.
        let moved = path.with_extension("old");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::copy(&moved, &path).unwrap();
    })
    .unwrap_err();
    assert!(
        matches!(
            err,
            IndexError::Fs(wardenlens_fsutil::FsError::IdentityMismatch)
        ),
        "{err:?}"
    );
}

#[test]
fn a_file_created_empty_by_a_refused_open_is_removed() {
    let f = fixture();
    write_private(&sidecar(&f, "-journal"), &[1u8; 8]);
    assert!(Index::open(&f.path).is_err());
    assert!(!f.path.exists());
}

#[test]
fn empty_regular_file_owned_by_us_is_adopted() {
    let f = fixture();
    write_private(&f.path, b"");
    let _ = Index::open(&f.path).unwrap();
}

/// A crash before the first checkpoint: the main file holds only the creation bootstrap (version
/// 0) and the `-wal` holds the migration and every row. This is what a new deployment looks like
/// for hours, so it must open with every row.
#[test]
fn a_crash_before_the_first_checkpoint_opens_with_every_row() {
    let live = private_tempdir();
    let lp = live.path().join("index.db");
    let mut idx = Index::open(&lp).unwrap();
    for k in 0..5 {
        idx.insert(&rec("cam1", BASE + k * 10_000, 1000, 10, 1), Tier::Hot)
            .unwrap();
    }
    let crash = private_tempdir();
    let cp = crash.path().join("index.db");
    for s in ["", "-wal"] {
        let (mut a, mut b) = (lp.as_os_str().to_owned(), cp.as_os_str().to_owned());
        a.push(s);
        b.push(s);
        std::fs::copy(&a, &b).unwrap();
        chmod(std::path::Path::new(&b), 0o600);
    }
    drop(idx);
    // Sanity of the setup: the crash image has a non-empty -wal and a main file of one page set.
    assert!(
        std::fs::metadata(format!("{}-wal", cp.display()))
            .unwrap()
            .len()
            > 32
    );
    let idx = Index::open(&cp).unwrap();
    assert_eq!(idx.bytes_by_tier().unwrap().hot.segments, 5);
}

// ---------------------------------------------------------------------------------------------
// The WAL header checksum (#145)
// ---------------------------------------------------------------------------------------------

mod wal_header {
    use std::io::Write;

    use super::*;
    use crate::open::{WalHeader, check_wal_header};

    /// SQLite's WAL checksum written out independently of the code under test.
    fn checksum(body: &[u8], big_endian: bool) -> [u8; 8] {
        let (mut a, mut b) = (0u32, 0u32);
        for w in body.chunks(8) {
            let rd = |x: &[u8]| {
                let x: [u8; 4] = x.try_into().unwrap();
                if big_endian {
                    u32::from_be_bytes(x)
                } else {
                    u32::from_le_bytes(x)
                }
            };
            a = a.wrapping_add(rd(&w[..4])).wrapping_add(b);
            b = b.wrapping_add(rd(&w[4..])).wrapping_add(a);
        }
        let mut out = [0u8; 8];
        out[..4].copy_from_slice(&a.to_be_bytes());
        out[4..].copy_from_slice(&b.to_be_bytes());
        out
    }

    /// A header with a correct checksum for `magic` and `page`.
    fn header(magic: u32, page: u32) -> [u8; 32] {
        let mut h = [0u8; 32];
        h[..4].copy_from_slice(&magic.to_be_bytes());
        h[4..8].copy_from_slice(&3_007_000u32.to_be_bytes());
        h[8..12].copy_from_slice(&page.to_be_bytes());
        h[12..16].copy_from_slice(&7u32.to_be_bytes());
        h[16..20].copy_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
        h[20..24].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        let sum = checksum(&h[..24], magic & 1 == 1);
        h[24..].copy_from_slice(&sum);
        h
    }

    fn main_header(page: u16) -> [u8; 100] {
        let mut m = [0u8; 100];
        m[16..18].copy_from_slice(&page.to_be_bytes());
        m
    }

    fn judge(wal_bytes: &[u8]) -> Result<WalHeader, IndexError> {
        let f = fixture();
        let wal = f.dir.path().join("w");
        let mut file = std::fs::File::create(&wal).unwrap();
        file.write_all(wal_bytes).unwrap();
        drop(file);
        check_wal_header(&std::fs::File::open(&wal).unwrap(), &main_header(4096))
    }

    #[test]
    fn a_correct_header_is_valid_for_both_byte_orders() {
        for magic in [0x377f_0682, 0x377f_0683] {
            let mut wal = header(magic, 4096).to_vec();
            wal.extend_from_slice(&[0xAB; 40]);
            assert!(
                matches!(judge(&wal), Ok(WalHeader::Valid)),
                "{magic:#x}: {:?}",
                judge(&wal)
            );
        }
    }

    #[test]
    fn a_real_sqlite_wal_header_is_valid() {
        let (f, mut idx) = open_new();
        idx.insert(&rec("c", BASE, 1000, 10, 1), Tier::Hot).unwrap();
        let wal = std::fs::read(format!("{}-wal", f.path.display())).unwrap();
        assert!(matches!(judge(&wal), Ok(WalHeader::Valid)));
        // The oracle agrees with SQLite's own bytes.
        assert_eq!(
            checksum(
                &wal[..24],
                u32::from_be_bytes(wal[..4].try_into().unwrap()) & 1 == 1
            ),
            wal[24..32]
        );
    }

    /// Every single-bit change of the 32 header bytes is `InvalidWal`: the checksum covers
    /// bytes 0..24 (a change of the page size, salts or counter shows) and bytes 24..32 are the
    /// checksum itself.
    #[test]
    fn every_single_bit_flip_of_the_header_is_an_invalid_wal() {
        for magic in [0x377f_0682, 0x377f_0683] {
            let base = header(magic, 4096);
            for bit in 0..(32 * 8) {
                let mut h = base;
                h[bit / 8] ^= 1 << (bit % 8);
                let mut wal = h.to_vec();
                wal.extend_from_slice(&[0xAB; 40]);
                assert!(
                    matches!(judge(&wal), Err(IndexError::InvalidWal)),
                    "{magic:#x} bit {bit}: {:?}",
                    judge(&wal)
                );
            }
        }
    }

    #[test]
    fn another_page_size_with_a_correct_checksum_is_foreign() {
        let mut wal = header(0x377f_0682, 8192).to_vec();
        wal.extend_from_slice(&[0xAB; 40]);
        assert!(matches!(judge(&wal), Err(IndexError::ForeignWal)));
    }
}

// ---------------------------------------------------------------------------------------------
// main_unreadable is a pass-list (#145)
// ---------------------------------------------------------------------------------------------

#[test]
fn main_unreadable_passes_only_what_says_the_file_cannot_answer() {
    use crate::open::main_unreadable;
    use rusqlite::ErrorCode::{self, *};
    // Every SQLite code, with the expected answer; a code that is not listed here is a real
    // error (`ErrorCode` is non-exhaustive, so the list is checked by hand against rusqlite).
    let all: [ErrorCode; 24] = [
        InternalMalfunction,
        PermissionDenied,
        OperationAborted,
        DatabaseBusy,
        DatabaseLocked,
        OutOfMemory,
        ReadOnly,
        OperationInterrupted,
        SystemIoFailure,
        DatabaseCorrupt,
        NotFound,
        DiskFull,
        CannotOpen,
        FileLockingProtocolFailed,
        SchemaChanged,
        TooBig,
        ConstraintViolation,
        TypeMismatch,
        ApiMisuse,
        NoLargeFileSupport,
        AuthorizationForStatementDenied,
        ParameterOutOfRange,
        NotADatabase,
        Unknown,
    ];
    for code in all {
        let want = matches!(code, DatabaseCorrupt | NotADatabase | Unknown);
        let e = IndexError::Sqlite {
            op: "t",
            code: Some(code),
        };
        assert_eq!(main_unreadable(&e), want, "{code:?}");
    }
    // Errors that are not SQLite codes.
    assert!(main_unreadable(&IndexError::Damaged));
    assert!(main_unreadable(&IndexError::UnexpectedSchema));
    // No code at all (not a SQLite failure) is a real error, not "the file cannot say".
    assert!(!main_unreadable(&IndexError::Sqlite {
        op: "t",
        code: None
    }));
    for real in [
        IndexError::Busy { op: "t" },
        IndexError::Io {
            op: "t",
            kind: std::io::ErrorKind::Other,
        },
        IndexError::ForeignWal,
        IndexError::InvalidWal,
        IndexError::NotAnIndex,
        IndexError::PendingJournal,
        IndexError::NotReadOnly { op: "t" },
        IndexError::Constraint { op: "t" },
    ] {
        assert!(!main_unreadable(&real), "{real:?}");
    }
}

/// A main file whose `index_meta` has no row cannot say its instance id: `Damaged`, not a bare
/// SQLite error, so the `-wal` probe lets the replayed view decide.
#[test]
fn a_missing_instance_id_row_is_damaged() {
    let (_f, idx) = open_new();
    idx.conn
        .execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM index_meta;")
        .unwrap();
    let e = crate::open::instance_id(&idx.conn).unwrap_err();
    assert!(matches!(e, IndexError::Damaged), "{e:?}");
}

/// A main file with a second name is refused for every state of the file and nothing changes
/// (two names would get two `-wal`/`-shm` pairs and lose each other's commits).
#[test]
fn a_hard_linked_main_file_is_refused_untouched_whether_empty_or_in_use() {
    // An empty file we adopt, and a live index with a `-wal`.
    let empty = fixture();
    std::fs::write(&empty.path, b"").unwrap();
    chmod(&empty.path, 0o600);
    // (A live index with a `-wal` held by this process is refused earlier, as already open; the
    // stand-in for another process keeps that state.)
    let (live, idx) = open_new();
    let _other = idx.into_foreign();
    for f in [&empty, &live] {
        let twin = f.dir.path().join("twin");
        std::fs::hard_link(&f.path, &twin).unwrap();
        let before = snapshot(f.dir.path());
        let err = Index::open(&f.path).unwrap_err();
        assert!(matches!(err, IndexError::HardLinkedIndex), "{err:?}");
        assert_eq!(before, snapshot(f.dir.path()));
    }
}

// ---- #175: a concurrent last close deletes the sidecars while we classify -------------------

use crate::open::{MAX_CLASSIFY_ATTEMPTS, Stage};

fn open_hooked(f: &Fixture, mut hook: impl FnMut(Stage)) -> Result<Index, IndexError> {
    Index::open_with_hooks(
        &f.path,
        crate::migrate::MIGRATIONS,
        || {},
        crate::open::BUSY_TIMEOUT,
        &mut hook,
    )
}

fn row_count(idx: &Index, camera: &str) -> usize {
    use wardenlens_core::storage::SegmentIndex;
    idx.list(&cam(camera), ts(0), ts(i64::MAX), 1000, None)
        .unwrap()
        .items
        .len()
}

/// An index with a live `-wal` holding three rows, still open by a stand-in for another process.
fn live_index_with_wal() -> (Fixture, crate::Foreign) {
    let (f, mut idx) = open_new();
    for k in 0..3 {
        idx.insert(&rec("c", BASE + k * 10_000, 1000, 10, 1), Tier::Hot)
            .unwrap();
    }
    assert!(std::fs::metadata(sidecar(&f, "-wal")).unwrap().len() > 0);
    (f, idx.into_foreign())
}

#[test]
fn a_last_close_between_the_sidecar_read_and_the_open_is_reread_and_the_open_succeeds() {
    let (f, idx) = live_index_with_wal();
    let mut live = Some(idx);
    let mut calls = Vec::new();
    let opened = open_hooked(&f, |stage| {
        calls.push(stage);
        if stage == Stage::AfterRead(0) {
            // The last connection closes: checkpoint, then `-wal` and `-shm` are deleted.
            drop(live.take());
            assert!(!sidecar(&f, "-wal").exists());
        }
    })
    .unwrap();
    assert_eq!(row_count(&opened, "c"), 3, "the checkpoint kept every row");
    assert_eq!(
        calls,
        [
            Stage::BeforeRead(0),
            Stage::AfterRead(0),
            Stage::BeforeRead(1),
            Stage::AfterRead(1)
        ],
        "exactly one retry"
    );
}

#[test]
fn a_wal_removed_by_hand_between_read_and_open_is_reread_too() {
    // The literal window of #175: `-wal` and `-shm` deleted between the read and the open.
    let (f, idx) = live_index_with_wal();
    let mut live = Some(idx);
    let opened = open_hooked(&f, |stage| {
        if stage == Stage::AfterRead(0) {
            drop(live.take());
            // Put the settled state back, then delete again, as the closer does.
            std::fs::write(sidecar(&f, "-wal"), b"").unwrap();
            chmod(&sidecar(&f, "-wal"), 0o600);
            std::fs::remove_file(sidecar(&f, "-wal")).unwrap();
        }
    })
    .unwrap();
    assert_eq!(row_count(&opened, "c"), 3);
}

#[test]
fn sidecars_that_keep_changing_end_in_a_typed_error_after_the_bound() {
    let (f, idx) = live_index_with_wal();
    let wal = std::fs::read(sidecar(&f, "-wal")).unwrap();
    drop(idx);
    let main_before = std::fs::read(&f.path).unwrap();
    let mut reads = 0;
    let err = open_hooked(&f, |stage| match stage {
        Stage::BeforeRead(_) => {
            reads += 1;
            write_private(&sidecar(&f, "-wal"), &wal);
        }
        Stage::AfterRead(_) => std::fs::remove_file(sidecar(&f, "-wal")).unwrap(),
    })
    .unwrap_err();
    assert!(matches!(err, IndexError::SidecarsChanging), "{err:?}");
    assert_eq!(reads, MAX_CLASSIFY_ATTEMPTS);
    assert_eq!(main_before, std::fs::read(&f.path).unwrap());
    assert!(f.path.exists(), "an existing index is never discarded");
}

#[test]
fn a_stray_pair_seen_across_a_close_is_reclassified_not_refused() {
    // An empty `-journal` next to an index is a stray sidecar; if it is gone by the time the
    // refusal is made, that verdict described a state that no longer exists.
    let (f, idx) = open_new();
    drop(idx);
    write_private(&sidecar(&f, "-journal"), b"");
    let opened = open_hooked(&f, |stage| {
        if stage == Stage::AfterRead(0) {
            std::fs::remove_file(sidecar(&f, "-journal")).unwrap();
        }
    });
    assert!(opened.is_ok(), "{:?}", opened.err());
}

#[test]
fn a_refusal_with_unchanged_sidecars_is_final_and_not_retried() {
    let (f, idx) = open_new();
    drop(idx);
    write_private(&sidecar(&f, "-journal"), b"");
    let mut reads = 0;
    let err = open_hooked(&f, |stage| {
        if matches!(stage, Stage::BeforeRead(_)) {
            reads += 1;
        }
    })
    .unwrap_err();
    assert!(
        matches!(err, IndexError::StraySidecar { suffix: "-journal" }),
        "{err:?}"
    );
    assert_eq!(reads, 1);
    assert!(sidecar(&f, "-journal").exists());
}

#[test]
fn a_file_populated_by_another_opener_is_not_discarded_by_a_refusal() {
    // We create the empty file, then another opener populates it (here: a copy of a real index)
    // and a refusal reaches `discard_if_created`. A populated index must never be unlinked.
    let donor = open_new();
    let donor_bytes = {
        let (f, idx) = donor;
        drop(idx);
        std::fs::read(&f.path).unwrap()
    };
    let f = fixture();
    let err = open_hooked(&f, |stage| {
        if stage == Stage::BeforeRead(0) {
            // Populate our inode in place, and leave an empty `-journal`: refused as stray.
            std::fs::write(&f.path, &donor_bytes).unwrap();
            write_private(&sidecar(&f, "-journal"), b"");
        }
    })
    .unwrap_err();
    assert!(
        matches!(err, IndexError::StraySidecar { suffix: "-journal" }),
        "{err:?}"
    );
    assert_eq!(donor_bytes, std::fs::read(&f.path).unwrap());
}

#[test]
fn a_file_replaced_after_creation_is_not_discarded_by_a_refusal() {
    let f = fixture();
    write_private(&sidecar(&f, "-journal"), b"");
    let err = open_hooked(&f, |stage| {
        if stage == Stage::BeforeRead(0) {
            std::fs::rename(&f.path, f.path.with_extension("old")).unwrap();
            write_private(&f.path, b"");
        }
    })
    .unwrap_err();
    assert!(matches!(err, IndexError::StraySidecar { .. }), "{err:?}");
    assert!(f.path.exists(), "the file now at the path is not ours");
}

// ---- #260: busy and locked are never damage; a torn lock-free read is not damage ------------

use crate::open::{CONFIRMATIONS, is_content_verdict};

/// Every SQLite busy and locked result code, primary and extended, is `Busy` (transient), never
/// `Damaged`, through every mapping the open uses; and none is a content verdict.
#[test]
fn every_busy_and_locked_code_is_busy_never_damage() {
    use rusqlite::ffi;
    let codes = [
        ffi::SQLITE_BUSY,
        ffi::SQLITE_BUSY_RECOVERY,
        ffi::SQLITE_BUSY_SNAPSHOT,
        ffi::SQLITE_BUSY_TIMEOUT,
        ffi::SQLITE_LOCKED,
        ffi::SQLITE_LOCKED_SHAREDCACHE,
        ffi::SQLITE_LOCKED_VTAB,
    ];
    for code in codes {
        let e = || rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
        for mapped in [
            crate::open::corruption_or("probe")(e()),
            IndexError::sqlite("probe")(e()),
        ] {
            assert!(
                matches!(mapped, IndexError::Busy { .. }),
                "{code}: {mapped:?}"
            );
            assert!(mapped.is_transient(), "{code}");
            assert!(!is_content_verdict(&mapped), "{code}");
        }
    }
}

/// `SidecarsChanging` says "try again", so it is transient.
#[test]
fn sidecars_changing_is_transient() {
    assert!(IndexError::SidecarsChanging.is_transient());
    assert!(!IndexError::Damaged.is_transient());
}

/// The pass-list of content verdicts: what can be a torn read, and nothing operational.
#[test]
fn only_content_verdicts_are_confirmed() {
    use rusqlite::ErrorCode::{CannotOpen, DatabaseBusy, DatabaseCorrupt, NotADatabase, Unknown};
    let sqlite = |code| IndexError::Sqlite { op: "x", code };
    for e in [
        IndexError::Damaged,
        IndexError::UnexpectedSchema,
        IndexError::NotAnIndex,
        IndexError::InvalidWal,
        IndexError::ForeignWal,
        IndexError::WrongApplicationId { found: 1 },
        IndexError::InvalidSchemaVersion { found: -1 },
        sqlite(Some(DatabaseCorrupt)),
        sqlite(Some(NotADatabase)),
        sqlite(Some(Unknown)),
    ] {
        assert!(is_content_verdict(&e), "{e:?}");
    }
    for e in [
        IndexError::Busy { op: "x" },
        IndexError::SidecarsChanging,
        IndexError::HardLinkedIndex,
        IndexError::AlreadyOpenInProcess,
        sqlite(Some(DatabaseBusy)),
        sqlite(Some(CannotOpen)),
        sqlite(None),
    ] {
        assert!(!is_content_verdict(&e), "{e:?}");
    }
}

/// A closed index with rows and the bytes of its main file.
fn closed_index_bytes() -> (Fixture, Vec<u8>) {
    let (f, mut idx) = open_new();
    for k in 0..40 {
        idx.insert(&rec("c", BASE + k * 10_000, 1000, 10, 1), Tier::Hot)
            .unwrap();
    }
    drop(idx);
    let bytes = std::fs::read(&f.path).unwrap();
    (f, bytes)
}

fn overwrite_at(f: &Fixture, at: u64, bytes: &[u8]) {
    use std::os::unix::fs::FileExt;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&f.path)
        .unwrap();
    file.write_all_at(bytes, at).unwrap();
}

/// The race of #260: the lock-free read of the main file overlaps the checkpoint of a process
/// that is closing the index and sees a half-written file. The write settles, so the second
/// judgement is sound: the open succeeds and loses nothing. Each torn shape is a different
/// refusal (not a database, a broken page, a schema read of garbage).
#[test]
fn a_torn_read_that_settles_is_not_reported_as_damage() {
    let (f, good) = closed_index_bytes();
    let shapes: [(&str, u64, Vec<u8>); 3] = [
        ("header", 0, vec![0x5a; 100]),
        ("first page body", 100, vec![0xff; 400]),
        ("a later page", 8192, vec![0xff; 64]),
    ];
    for (name, at, junk) in shapes {
        let mut judged = 0_u32;
        let opened = open_hooked(&f, |stage| match stage {
            Stage::BeforeRead(n) => {
                judged += 1;
                if n == 1 {
                    // The checkpoint finished.
                    overwrite_at(&f, 0, &good);
                }
            }
            Stage::AfterRead(0) => overwrite_at(&f, at, &junk),
            Stage::AfterRead(_) => {}
        })
        .unwrap_or_else(|e| panic!("{name}: a torn read settled but the open said {e:?}"));
        assert_eq!(row_count(&opened, "c"), 40, "{name}");
        assert_eq!(judged, 2, "{name}: exactly one repeat");
        drop(opened);
        assert_eq!(std::fs::read(&f.path).unwrap(), good, "{name}");
    }
}

/// Real damage is stable: it is still reported, after exactly `CONFIRMATIONS` judgements, and
/// the file is untouched.
#[test]
fn stable_damage_is_still_reported_after_the_confirmations() {
    let (f, _good) = closed_index_bytes();
    overwrite_at(&f, 8192, &[0xff; 64]);
    let before = snapshot(f.dir.path());
    let mut judged = 0_u32;
    let err = open_hooked(&f, |stage| {
        if matches!(stage, Stage::BeforeRead(_)) {
            judged += 1;
        }
    })
    .unwrap_err();
    assert!(matches!(err, IndexError::Damaged), "{err:?}");
    assert_eq!(judged, CONFIRMATIONS);
    assert_eq!(before, snapshot(f.dir.path()));
    // A file that is not a database at all, too.
    let g = fixture();
    write_private(&g.path, &[0x41; 5000]);
    let err = Index::open(&g.path).unwrap_err();
    assert!(matches!(err, IndexError::NotAnIndex), "{err:?}");
    assert_eq!(std::fs::read(&g.path).unwrap(), vec![0x41; 5000]);
}

/// A connection that holds the database exclusively makes the opener wait out the busy timeout
/// and report `Busy` (transient, "try again"), never `Damaged`, and changes nothing.
#[test]
fn a_held_exclusive_lock_is_busy_not_damaged() {
    let (f, mut idx) = open_new();
    for k in 0..3 {
        idx.insert(&rec("c", BASE + k * 10_000, 1000, 10, 1), Tier::Hot)
            .unwrap();
    }
    drop(idx);
    // Another process in exclusive locking mode: it holds the wal-index; nobody else can read.
    let holder = raw(&f.path);
    holder
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE;")
        .unwrap();
    // The first access in exclusive mode takes the locks and keeps them.
    let n: i64 = holder
        .query_row("SELECT count(*) FROM segments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 3);
    let before = snapshot(f.dir.path());
    let err = Index::open(&f.path).unwrap_err();
    assert!(
        matches!(err, IndexError::Busy { .. }),
        "a held lock must be Busy, got {err:?}"
    );
    assert!(err.is_transient());
    assert_eq!(before, snapshot(f.dir.path()));
    drop(holder);
}

/// The count is of consecutive judgements: a refusal across a sidecar change restarts it, and a
/// content verdict on unchanged sidecars counts up to `CONFIRMATIONS` and then stands.
#[test]
fn the_confirmation_count_restarts_when_the_files_changed() {
    use crate::open::{Confirm, Fingerprint, Sidecars, settle_refusal};
    let (f, _good) = closed_index_bytes();
    let held = crate::registry::open_registered_existing(&f.path).unwrap();
    let file = held.file().unwrap();
    let before = Sidecars::read(&f.path).unwrap();
    let fp = Fingerprint::read(&f.path, file).unwrap();
    let mut n = Confirm::default();
    // Unchanged files: counts, then stands on the last.
    for want in 1..CONFIRMATIONS {
        settle_refusal(&f.path, file, before, fp, IndexError::Damaged, &mut n).unwrap();
        assert_eq!(n.count, want);
    }
    let e = settle_refusal(&f.path, file, before, fp, IndexError::Damaged, &mut n).unwrap_err();
    assert!(matches!(e, IndexError::Damaged), "{e:?}");
    // The main file written meanwhile (same sidecars, even the same length): not trusted, restart.
    let mut n = Confirm::default();
    n.count = CONFIRMATIONS - 1;
    overwrite_at(&f, 8192, &[1, 2, 3]);
    settle_refusal(&f.path, file, before, fp, IndexError::Damaged, &mut n).unwrap();
    assert_eq!(n.count, 0);
    // The change counter alone differs: restart too.
    let fp2 = Fingerprint::read(&f.path, file).unwrap();
    let mut n = Confirm::default();
    n.count = CONFIRMATIONS - 1;
    overwrite_at(&f, 24, &[9, 9, 9, 9]);
    settle_refusal(&f.path, file, before, fp2, IndexError::Damaged, &mut n).unwrap();
    assert_eq!(n.count, 0);
    // A sidecar appeared since the attempt read them: restart.
    let fp3 = Fingerprint::read(&f.path, file).unwrap();
    let mut n = Confirm::default();
    n.count = CONFIRMATIONS - 1;
    write_private(&sidecar(&f, "-wal"), b"");
    settle_refusal(&f.path, file, before, fp3, IndexError::Damaged, &mut n).unwrap();
    assert_eq!(n.count, 0);
    // A non-content refusal stands at once, whatever the count.
    let now = Sidecars::read(&f.path).unwrap();
    let fp4 = Fingerprint::read(&f.path, file).unwrap();
    let e = settle_refusal(
        &f.path,
        file,
        now,
        fp4,
        IndexError::Busy { op: "x" },
        &mut n,
    )
    .unwrap_err();
    assert!(matches!(e, IndexError::Busy { .. }), "{e:?}");
}

/// Both "kept changing" errors: the wording names the real cause, and only the one that follows a
/// damaged-looking read tells the operator damage is possible and what to do.
#[test]
fn the_changing_errors_say_what_is_known() {
    let plain = IndexError::SidecarsChanging.to_string();
    assert!(
        plain.contains("kept changing while it was checked"),
        "{plain}"
    );
    assert!(plain.contains("try again"), "{plain}");
    assert!(!plain.contains("damaged"), "{plain}");
    let unverified = IndexError::ChangingWhileUnverified.to_string();
    assert!(unverified.contains("may be damaged"), "{unverified}");
    assert!(unverified.contains("stop the service"), "{unverified}");
    assert!(unverified.contains("run again"), "{unverified}");
    assert!(IndexError::ChangingWhileUnverified.is_transient());
}

/// Real damage next to a writer that keeps growing its `-wal` never lets the check settle: the
/// answer is `ChangingWhileUnverified` (it may be damaged), not the reassuring `SidecarsChanging`
/// and not a false `Damaged`; a sound index in the same situation is plain `SidecarsChanging`
/// (or opens). Nothing is modified, for both opens.
#[test]
fn damage_next_to_a_growing_wal_is_changing_while_unverified() {
    use std::io::Write;
    let grow = |f: &Fixture| {
        let mut w = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(sidecar(f, "-wal"))
            .unwrap();
        w.write_all(&[0u8; 64]).unwrap();
        chmod(&sidecar(f, "-wal"), 0o600);
    };
    for read_only in [false, true] {
        let (f, _good) = closed_index_bytes();
        overwrite_at(&f, 8192, &[0xff; 64]);
        let main = std::fs::read(&f.path).unwrap();
        let hook = |stage: Stage| {
            if matches!(stage, Stage::AfterRead(_)) {
                grow(&f);
            }
        };
        let err = if read_only {
            crate::readonly::open_read_only_hooked(
                &f.path,
                crate::migrate::MIGRATIONS,
                || {},
                || {},
                &mut { hook },
            )
            .map(drop)
            .unwrap_err()
        } else {
            open_hooked(&f, hook).map(drop).unwrap_err()
        };
        assert!(
            matches!(err, IndexError::ChangingWhileUnverified),
            "read_only {read_only}: {err:?}"
        );
        assert_eq!(std::fs::read(&f.path).unwrap(), main);
    }
}

/// ADR 0009 section 5.2: the scoped busy timeout is 0.5 s inside the closure and 5 s after it.
#[test]
fn the_scoped_busy_timeout_is_short_inside_and_restored_after() {
    let (_f, mut idx) = open_new();
    assert_eq!(idx.busy_timeout().unwrap(), crate::BUSY_TIMEOUT);
    let inside = idx
        .with_busy_timeout(Duration::from_millis(500), |i| i.busy_timeout().unwrap())
        .unwrap();
    assert_eq!(inside, Duration::from_millis(500));
    assert_eq!(idx.busy_timeout().unwrap(), crate::BUSY_TIMEOUT);
}

/// A panic in the closure still restores the default (no other caller sees 0.5 s).
#[test]
fn the_scoped_busy_timeout_is_restored_when_the_closure_panics() {
    let (_f, mut idx) = open_new();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = idx.with_busy_timeout(Duration::from_millis(500), |_| -> () {
            panic!("the scoped work panics")
        });
    }));
    assert!(r.is_err());
    assert_eq!(idx.busy_timeout().unwrap(), crate::BUSY_TIMEOUT);
}

/// A nested scope restores the enclosing scope's value, not the default, and the outer one then
/// restores the default; a panic in the inner one leaves the outer value in force.
#[test]
fn a_nested_scoped_busy_timeout_restores_the_enclosing_value() {
    let (_f, mut idx) = open_new();
    let (a, b) = (Duration::from_millis(500), Duration::from_millis(100));
    let seen = idx
        .with_busy_timeout(a, |i| {
            let inner = i
                .with_busy_timeout(b, |j| j.busy_timeout().unwrap())
                .unwrap();
            (inner, i.busy_timeout().unwrap())
        })
        .unwrap();
    assert_eq!(
        seen,
        (b, a),
        "inside the inner, then back to the outer's value"
    );
    assert_eq!(idx.busy_timeout().unwrap(), crate::BUSY_TIMEOUT);
    let after_panic = idx
        .with_busy_timeout(a, |i| {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = i.with_busy_timeout(b, |_| -> () { panic!("inner panics") });
            }));
            assert!(r.is_err());
            i.busy_timeout().unwrap()
        })
        .unwrap();
    assert_eq!(after_panic, a);
    assert_eq!(idx.busy_timeout().unwrap(), crate::BUSY_TIMEOUT);
}
