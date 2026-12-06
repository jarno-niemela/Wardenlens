//! Ticket #434 (ADR 0009 section 7 form B): the read-only handle that lives next to the one
//! `Index` of the process, and the first-start `auth_keys` row.

use wardenlens_core::user::Role;

use super::*;
use crate::IndexReader;
use crate::error::IndexError;

const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";

fn add(idx: &mut Index, name: &str) {
    idx.add_user(&wardenlens_core::auth_store::NewUser {
        name: wardenlens_core::user::Username::parse(name).unwrap(),
        role: Role::Viewer,
        password_hash: wardenlens_core::user::PasswordHash::new(HASH).unwrap(),
        now: UnixMs::new(BASE).unwrap(),
    })
    .unwrap();
}

#[test]
fn the_reader_coexists_with_the_open_index_and_sees_its_committed_writes() {
    let (_f, mut idx) = open_new();
    let reader = idx.open_reader().unwrap();
    assert_eq!(reader.auth_generation().unwrap(), 0);
    assert!(reader.list_users().unwrap().is_empty());
    add(&mut idx, "alice");
    assert_eq!(reader.auth_generation().unwrap(), 1);
    let users = reader.list_users().unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].name.as_str(), "alice");
    add(&mut idx, "bob");
    assert_eq!(reader.auth_generation().unwrap(), 2);
    assert_eq!(reader.list_users().unwrap().len(), 2);
    // The main handle still writes after the reader read (no lock was left behind).
    add(&mut idx, "carol");
    assert_eq!(reader.list_users().unwrap().len(), 3);
}

#[test]
fn the_reader_cannot_write_sqlite_refuses_at_run_time() {
    let (_f, idx) = open_new();
    let reader = idx.open_reader().unwrap();
    for stmt in [
        "INSERT INTO auth_keys (id, csrf_key) VALUES (1, zeroblob(32))",
        "UPDATE auth_generation SET n = 99",
        "DELETE FROM users",
        "CREATE TABLE t (x)",
        "PRAGMA user_version = 99",
    ] {
        let err = reader.raw().execute_batch(stmt).unwrap_err();
        assert_eq!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::ReadOnly),
            "{stmt}: {err:?}"
        );
    }
    assert_eq!(reader.auth_generation().unwrap(), 0);
    assert!(reader.raw().is_readonly(rusqlite::MAIN_DB).unwrap());
}

#[test]
fn the_reader_survives_the_index_being_dropped_and_keeps_the_file_registered() {
    let (f, mut idx) = open_new();
    add(&mut idx, "alice");
    let reader = idx.open_reader().unwrap();
    drop(idx);
    // The registry entry lives as long as the reader: a second read-write open is refused.
    assert!(matches!(
        Index::open(&f.path),
        Err(IndexError::AlreadyOpenInProcess)
    ));
    assert_eq!(reader.list_users().unwrap().len(), 1);
    drop(reader);
    drop(Index::open(&f.path).unwrap());
}

#[test]
fn a_reader_of_a_swapped_path_is_refused() {
    let (f, idx) = open_new();
    let moved = f.dir.path().join("moved.db");
    std::fs::rename(&f.path, &moved).unwrap();
    // The path no longer names the file the index verified (here: nothing at all).
    assert!(idx.open_reader().is_err());
    // A different file in its place has another identity.
    std::fs::write(&f.path, b"x").unwrap();
    assert!(matches!(
        idx.open_reader(),
        Err(IndexError::Fs(_) | IndexError::Sqlite { .. } | IndexError::NotAnIndex)
    ));
}

#[test]
fn the_reader_is_a_read_only_connection_on_the_same_wal_file() {
    let (_f, idx) = open_new();
    let reader = idx.open_reader().unwrap();
    let mode: String = reader
        .raw()
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn the_reader_is_send() {
    fn is_send<T: Send>() {}
    is_send::<IndexReader>();
}

// --- auth_keys: first start ---------------------------------------------------------------

#[test]
fn a_new_index_has_no_key_until_ensure_auth_keys_creates_it() {
    let (_f, mut idx) = open_new();
    assert!(idx.csrf_key().unwrap().is_none());
    idx.ensure_auth_keys().unwrap();
    let key = idx.csrf_key().unwrap().unwrap();
    assert_ne!(key.as_bytes(), &[0u8; 32]);
}

#[test]
fn a_second_start_keeps_the_key_and_writes_nothing() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    idx.ensure_auth_keys().unwrap();
    let first = *idx.csrf_key().unwrap().unwrap().as_bytes();
    let gen_before = idx.auth_generation().unwrap();
    drop(idx);
    let mut idx = Index::open(&f.path).unwrap();
    // The random source must not even be asked: the row exists.
    idx.ensure_auth_keys_with(|_| Err(IndexError::RandomUnavailable))
        .unwrap();
    idx.ensure_auth_keys().unwrap();
    assert_eq!(*idx.csrf_key().unwrap().unwrap().as_bytes(), first);
    assert_eq!(idx.auth_generation().unwrap(), gen_before);
}

#[test]
fn ensure_auth_keys_is_insert_or_ignore_when_the_row_appears_in_between() {
    // The generator ran (no row was seen), but the row is there when the insert runs: the
    // existing key wins and nothing is replaced.
    let (_f, mut idx) = open_new();
    idx.ensure_auth_keys_with(|b| {
        b.fill(7);
        Ok(())
    })
    .unwrap();
    assert_eq!(*idx.csrf_key().unwrap().unwrap().as_bytes(), [7u8; 32]);
    let meta_gen = |idx: &Index| -> i64 {
        idx.conn
            .query_row("SELECT generation FROM index_meta", [], |r| r.get(0))
            .unwrap()
    };
    let before = meta_gen(&idx);
    assert!(!idx.insert_auth_key([9u8; 32]).unwrap());
    // An ignored insert is rolled back: no commit, no generation bump.
    assert_eq!(meta_gen(&idx), before);
    assert_eq!(*idx.csrf_key().unwrap().unwrap().as_bytes(), [7u8; 32]);
}

#[test]
fn the_creation_does_not_move_the_auth_generation() {
    let (_f, mut idx) = open_new();
    let g = idx.auth_generation().unwrap();
    idx.ensure_auth_keys().unwrap();
    assert_eq!(idx.auth_generation().unwrap(), g);
}

#[test]
fn two_new_indexes_get_different_keys() {
    let (_f1, mut a) = open_new();
    let (_f2, mut b) = open_new();
    a.ensure_auth_keys().unwrap();
    b.ensure_auth_keys().unwrap();
    assert_ne!(
        a.csrf_key().unwrap().unwrap().as_bytes(),
        b.csrf_key().unwrap().unwrap().as_bytes()
    );
}

#[test]
fn a_failing_random_source_is_its_own_error_and_creates_no_row() {
    let (_f, mut idx) = open_new();
    let err = idx
        .ensure_auth_keys_with(|_| Err(IndexError::RandomUnavailable))
        .unwrap_err();
    assert!(matches!(err, IndexError::RandomUnavailable), "{err:?}");
    assert!(err.to_string().contains("random"), "{err}");
    assert!(idx.csrf_key().unwrap().is_none());
}

#[test]
fn the_reader_reads_the_key_the_main_handle_created() {
    let (_f, mut idx) = open_new();
    let reader = idx.open_reader().unwrap();
    assert!(reader.csrf_key().unwrap().is_none());
    idx.ensure_auth_keys().unwrap();
    assert_eq!(
        reader.csrf_key().unwrap().unwrap().as_bytes(),
        idx.csrf_key().unwrap().unwrap().as_bytes()
    );
}

#[test]
fn the_key_never_shows_in_debug() {
    let (_f, mut idx) = open_new();
    idx.ensure_auth_keys_with(|b| {
        b.fill(0x5A);
        Ok(())
    })
    .unwrap();
    let key = idx.csrf_key().unwrap().unwrap();
    let shown = format!("{key:?}");
    assert!(
        !shown.contains("90") && !shown.contains("5a") && !shown.contains("5A"),
        "{shown}"
    );
    assert!(!shown.contains('['), "{shown}");
    let reader = idx.open_reader().unwrap();
    assert!(!format!("{reader:?}").contains("5a"));
    assert!(!format!("{idx:?}").contains("5a"));
}

#[test]
fn a_stored_key_of_the_wrong_length_is_a_corrupt_row_not_a_panic() {
    let (_f, idx) = open_new();
    // The CHECK refuses a wrong length, so the decoder is exercised directly.
    let err = crate::reader::decode_key(&[1u8; 5]).unwrap_err();
    assert!(matches!(err, IndexError::CorruptAuthRow { .. }), "{err:?}");
    drop(idx);
}

// --- round 2: descriptors, generation, random, sidecars, symlink ------------------------------

/// How many snapshots of `/proc/locks` `holds_posix_lock` takes before it says "no".
const SNAPSHOT_ATTEMPTS: usize = 200;

/// The POSIX (fcntl) locks this process holds on inode `ino`, from one read of `/proc/locks`.
///
/// One read is **not** a reliable snapshot (#550): the kernel renders `/proc/locks` a page at a
/// time and resumes each page by position, so when any thread or process on the host takes or
/// drops a lock between two pages, a lock that is held all along can be missing from that read.
fn posix_locks_in_one_read(ino: u64) -> usize {
    let pid = std::process::id().to_string();
    let suffix = format!(":{ino}");
    std::fs::read_to_string("/proc/locks")
        .unwrap()
        .lines()
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.contains(&"POSIX")
                && f.contains(&pid.as_str())
                && f.iter().any(|w| w.ends_with(&suffix))
        })
        .count()
}

/// Whether this process holds a POSIX lock on inode `ino`: true when any of up to
/// `SNAPSHOT_ATTEMPTS` consecutive reads of `/proc/locks` lists one. A read can miss a held lock
/// (see `posix_locks_in_one_read`) but never invents one for this process and inode, and a lock
/// that is really gone is missing from every read, so the answer is exact. Bounded by a count,
/// not a clock (TEST-5).
fn holds_posix_lock(ino: u64) -> bool {
    (0..SNAPSHOT_ATTEMPTS).any(|_| posix_locks_in_one_read(ino) > 0)
}

#[test]
fn dropping_the_index_keeps_the_readers_posix_lock_without_any_further_read() {
    use std::os::unix::fs::MetadataExt;
    let (f, mut idx) = open_new();
    add(&mut idx, "alice");
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    let reader = idx.open_reader().unwrap();
    assert_eq!(reader.list_users().unwrap().len(), 1);
    assert!(holds_posix_lock(ino), "WAL connections hold a shared lock");
    drop(idx);
    // No read in between: a close of the `flock` dup would have dropped the lock already.
    assert!(holds_posix_lock(ino));
    drop(reader);
}

#[test]
fn a_negative_generation_is_a_corrupt_row_not_zero() {
    let (_f, idx) = open_new();
    idx.raw_for_test()
        .execute_batch("UPDATE auth_generation SET n = -1")
        .unwrap();
    let reader = idx.open_reader().unwrap();
    for r in [reader.auth_generation(), idx.auth_generation()] {
        assert!(matches!(r, Err(IndexError::CorruptAuthRow { .. })), "{r:?}");
    }
    assert!(crate::reader::decode_generation(-1).is_err());
    assert_eq!(crate::reader::decode_generation(0).unwrap(), 0);
    assert_eq!(
        crate::reader::decode_generation(i64::MAX).unwrap(),
        i64::MAX as u64
    );
}

#[test]
fn the_os_random_source_fills_the_key() {
    let mut a = [0u8; 32];
    let mut b = [0u8; 32];
    crate::reader::os_random(&mut a).unwrap();
    crate::reader::os_random(&mut b).unwrap();
    assert_ne!(a, [0u8; 32]);
    assert_ne!(a, b);
}

#[test]
fn a_symlink_at_the_index_path_is_refused_by_the_reader() {
    let (f, idx) = open_new();
    let copy = f.path.with_file_name("copy.db");
    std::fs::copy(&f.path, &copy).unwrap();
    std::fs::remove_file(&f.path).unwrap();
    std::os::unix::fs::symlink(&copy, &f.path).unwrap();
    assert!(idx.open_reader().is_err());
}

#[test]
fn a_hostile_sidecar_after_the_reader_open_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let (f, idx) = open_new();
    // A stray `-journal` next to a live WAL index.
    let journal = f.path.with_file_name("index.db-journal");
    std::fs::write(&journal, b"x").unwrap();
    std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o600)).unwrap();
    let r = idx.open_reader();
    assert!(matches!(r, Err(IndexError::PendingJournal)), "{r:?}");
    std::fs::remove_file(&journal).unwrap();
    // A group-readable `-shm`.
    let shm = f.path.with_file_name("index.db-shm");
    let mode = std::fs::metadata(&shm).unwrap().permissions().mode();
    std::fs::set_permissions(&shm, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(matches!(
        idx.open_reader(),
        Err(IndexError::InsecureSidecar { .. })
    ));
    std::fs::set_permissions(&shm, std::fs::Permissions::from_mode(mode & 0o777)).unwrap();
    assert!(idx.open_reader().is_ok());
}

/// #550 regression: `holds_posix_lock` answers true for a lock that is held all along while other
/// threads take and drop locks (as the parallel tests, and other processes on the host, do). A
/// single read of `/proc/locks` misses it in a large share of reads under this churn, so a version
/// that takes one snapshot fails here with near certainty. Bounded by counts, not time (TEST-5).
#[test]
fn a_held_lock_is_always_seen_while_other_threads_churn_locks() {
    use std::os::unix::fs::MetadataExt;
    let (f, mut idx) = open_new();
    add(&mut idx, "alice");
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    let reader = idx.open_reader().unwrap();
    assert_eq!(reader.list_users().unwrap().len(), 1);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let churn: Vec<_> = (0..8)
        .map(|_| {
            let stop = std::sync::Arc::clone(&stop);
            std::thread::spawn(move || {
                // Enough entries that the table spans several pages of the kernel's output.
                let files: Vec<_> = (0..24).map(|_| tempfile::tempfile().unwrap()).collect();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for file in &files {
                        file.lock().unwrap();
                    }
                    for file in &files {
                        file.unlock().unwrap();
                    }
                }
            })
        })
        .collect();
    let unseen = (0..300).filter(|_| !holds_posix_lock(ino)).count();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for h in churn {
        h.join().unwrap();
    }
    assert_eq!(unseen, 0, "a held lock went unseen {unseen} times");
    // A lock that is gone is reported gone: no snapshot invents one.
    drop(reader);
    drop(idx);
    assert!(!holds_posix_lock(ino));
}
