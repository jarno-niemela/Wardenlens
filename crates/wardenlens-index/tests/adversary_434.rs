//! Adversarial tests for #434 (PR #455): the read-only `IndexReader` next to the `Index` and the
//! first-start `auth_keys` row. Synthetic data on temp databases only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use wardenlens_core::auth_store::NewUser;
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, Username};
use wardenlens_index::{Index, IndexError};

const T0: i64 = 1_700_000_000_000;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";
const CHILD_PATH: &str = "WARDENLENS_ADV434_CHILD_PATH";
const CHILD_NAME: &str = "WARDENLENS_ADV434_CHILD_NAME";
const CHILD_EXCLUSIVE: &str = "WARDENLENS_ADV434_CHILD_EXCLUSIVE";

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture() -> Fx {
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = d.path().join("index.db");
    Fx { _dir: d, path }
}

fn add(idx: &mut Index, name: &str) {
    idx.add_user(&NewUser {
        name: Username::parse(name).unwrap(),
        role: Role::Viewer,
        password_hash: PasswordHash::new(HASH).unwrap(),
        now: UnixMs::new(T0).unwrap(),
    })
    .unwrap();
}

/// The POSIX (fcntl) locks this process holds on the file `ino`, from `/proc/locks`.
fn posix_locks_on(ino: u64) -> Vec<String> {
    let pid = std::process::id().to_string();
    let suffix = format!(":{ino}");
    // #434 r2 (controller): one read(2) of /proc/locks; read_to_string takes
    // several reads and can double or drop a line if another process locks
    // in between.
    let mut buf = vec![0u8; 1 << 20];
    let n =
        std::io::Read::read(&mut std::fs::File::open("/proc/locks").unwrap(), &mut buf).unwrap();
    buf.truncate(n);
    String::from_utf8(buf)
        .unwrap()
        .lines()
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.contains(&"POSIX")
                && f.contains(&pid.as_str())
                && f.iter().any(|w| w.ends_with(&suffix))
        })
        .map(|l| {
            l.split_once(':')
                .map_or(l, |(_, rest)| rest)
                .trim()
                .to_owned()
        })
        .collect()
}

/// Descriptors of this process that name `path`.
fn fds_on(path: &Path) -> usize {
    let want = std::fs::canonicalize(path).unwrap();
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| std::fs::read_link(e.path()).is_ok_and(|t| t == want))
        .count()
}

/// Runs `child_opens_adds_and_closes` in another process: `Index::open`, add a user, drop.
fn run_child(path: &Path, name: &str) -> bool {
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(["--exact", "child_opens_adds_and_closes", "--test-threads=1"])
        .env(CHILD_PATH, path)
        .env(CHILD_NAME, name)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Hang guard only.
    let (tx, rx) = std::sync::mpsc::channel();
    let id = child.id();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(status) => status.unwrap().success(),
        Err(e) => panic!("child {id} hung: {e}"),
    }
}

/// Another process takes the file in SQLite's exclusive locking mode (which needs the exclusive
/// lock that every live connection's shared lock blocks) and adds an admin. Returns whether the
/// child got the lock and committed.
fn child_exclusive_write(path: &Path) -> bool {
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "child_exclusive_writer",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(CHILD_EXCLUSIVE, path)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains("EXCL=Ok")
}

/// The helper run by `child_exclusive_write`; a no-op when run as an ordinary test.
#[test]
fn child_exclusive_writer() {
    let Some(path) = std::env::var_os(CHILD_EXCLUSIVE) else {
        return;
    };
    let c = rusqlite::Connection::open(Path::new(&path)).unwrap();
    c.execute_batch("PRAGMA locking_mode = EXCLUSIVE").unwrap();
    let r = c.execute_batch(&format!(
        "BEGIN EXCLUSIVE; INSERT INTO users (name, role, password_hash, created_at_ms, \
         password_changed_at_ms) VALUES ('mallory', 2, '{HASH}', {T0}, {T0}); COMMIT"
    ));
    let mut out = std::io::stdout();
    std::io::Write::write_all(&mut out, format!("EXCL={r:?}\n").as_bytes()).unwrap();
    drop(c);
}

/// The helper run by `run_child`; a no-op when run as an ordinary test.
#[test]
fn child_opens_adds_and_closes() {
    let (Some(path), Some(name)) = (std::env::var_os(CHILD_PATH), std::env::var(CHILD_NAME).ok())
    else {
        return;
    };
    let mut idx = Index::open(Path::new(&path)).unwrap();
    add(&mut idx, &name);
    drop(idx);
}

// --- POSIX locks: the reader must keep SQLite's locks once the Index is gone ----------------

#[test]
fn dropping_the_index_keeps_the_live_readers_posix_lock_on_the_index_file() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    let reader = idx.open_reader().unwrap();
    assert_eq!(reader.list_users().unwrap().len(), 1);
    let before = posix_locks_on(ino);
    assert!(!before.is_empty(), "WAL connections hold a shared lock");
    drop(idx);
    // The reader's SQLite connection still believes it holds its shared lock on the file; a
    // descriptor close outside SQLite (the `FileLock` dup or the Index connection) must not
    // have dropped it.
    assert_eq!(reader.list_users().unwrap().len(), 1);
    assert!(
        !posix_locks_on(ino).is_empty(),
        "the reader outlives the Index with no POSIX lock on the file (was {before:?})"
    );
}

#[test]
fn another_process_cannot_take_the_exclusive_lock_under_a_live_reader() {
    // Consequence of the lost lock: with only the reader left, another process takes SQLite's
    // exclusive lock, commits an admin outside the shared WAL index, and the reader (the auth
    // snapshot source) keeps serving the old users and the old generation.
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let reader = idx.open_reader().unwrap();
    assert_eq!(reader.list_users().unwrap().len(), 1);
    // Control: while the Index lives, the exclusive lock is refused.
    assert!(!child_exclusive_write(&f.path), "control");
    drop(idx);
    let wrote = child_exclusive_write(&f.path);
    let seen = reader.list_users().unwrap().len();
    let generation = reader.auth_generation().unwrap();
    drop(reader);
    let truth = Index::open(&f.path).unwrap().list_users().unwrap().len();
    assert!(
        !wrote && seen == truth,
        "another process got the exclusive lock under the live reader (wrote {wrote}); the \
         reader sees {seen} users at generation {generation}, the file has {truth}"
    );
}

#[test]
fn dropping_the_reader_keeps_the_index_posix_lock() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    let before = posix_locks_on(ino);
    for _ in 0..50 {
        let r = idx.open_reader().unwrap();
        r.auth_generation().unwrap();
        drop(r);
    }
    assert_eq!(posix_locks_on(ino), before);
    add(&mut idx, "alice");
    assert_eq!(posix_locks_on(ino), before);
}

#[test]
fn another_process_closing_the_last_handle_does_not_leave_the_reader_stale() {
    // After the Index is gone, ordinary Index opens by other processes must stay visible to the
    // live reader (no checkpoint-and-delete of the `-wal` under it).
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let reader = idx.open_reader().unwrap();
    assert_eq!(reader.list_users().unwrap().len(), 1);
    drop(idx);
    assert!(run_child(&f.path, "bob"));
    assert!(run_child(&f.path, "carol"));
    let names: Vec<String> = reader
        .list_users()
        .unwrap()
        .into_iter()
        .map(|u| u.name.as_str().to_owned())
        .collect();
    assert_eq!(names, ["alice", "bob", "carol"]);
    assert_eq!(reader.auth_generation().unwrap(), 3);
}

#[test]
fn another_process_writes_are_seen_by_a_reader_while_the_index_lives() {
    // Control for the test above: with the Index alive the same sequence is fine.
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let reader = idx.open_reader().unwrap();
    assert!(run_child(&f.path, "bob"));
    assert!(run_child(&f.path, "carol"));
    assert_eq!(reader.list_users().unwrap().len(), 3);
    drop(idx);
}

// --- open_reader: descriptors and paths ---------------------------------------------------

#[test]
fn repeated_reader_opens_do_not_accumulate_descriptors() {
    let f = fixture();
    let idx = Index::open(&f.path).unwrap();
    let r = idx.open_reader().unwrap();
    r.auth_generation().unwrap();
    drop(r);
    let base = fds_on(&f.path);
    for _ in 0..200 {
        let r = idx.open_reader().unwrap();
        r.auth_generation().unwrap();
        drop(r);
    }
    assert!(fds_on(&f.path) <= base + 1, "{} > {base}", fds_on(&f.path));
}

#[test]
fn a_reader_through_a_symlink_to_the_same_file_is_refused() {
    let f = fixture();
    let idx = Index::open(&f.path).unwrap();
    let real = f.path.with_file_name("real.db");
    // Hard-link to keep the inode, then replace the path with a symlink to it.
    std::fs::hard_link(&f.path, &real).unwrap();
    std::fs::remove_file(&f.path).unwrap();
    std::os::unix::fs::symlink(&real, &f.path).unwrap();
    assert!(idx.open_reader().is_err());
}

#[test]
fn a_reader_after_the_parent_directory_is_swapped_is_refused() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let dir = f.path.parent().unwrap().to_path_buf();
    let moved = dir.with_extension("moved");
    std::fs::rename(&dir, &moved).unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A different, valid index at the same path.
    {
        let mut other = Index::open(&f.path).unwrap();
        add(&mut other, "mallory");
    }
    assert!(idx.open_reader().is_err());
    drop(idx);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::rename(&moved, &dir).unwrap();
}

#[test]
fn many_readers_and_the_index_drop_in_any_order_and_release_the_registry() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let readers: Vec<_> = (0..8).map(|_| idx.open_reader().unwrap()).collect();
    drop(idx);
    for (i, r) in readers.into_iter().enumerate().rev() {
        assert_eq!(r.list_users().unwrap().len(), 1, "reader {i}");
        drop(r);
    }
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(idx.list_users().unwrap().len(), 1);
}

#[test]
fn a_reader_sees_a_consistent_count_across_a_long_series_of_writes() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let reader = idx.open_reader().unwrap();
    for i in 0..60u32 {
        add(&mut idx, &format!("u{i}"));
        if i % 7 == 0 {
            let users = reader.list_users().unwrap();
            assert_eq!(users.len(), usize::try_from(i + 1).unwrap());
            assert_eq!(reader.auth_generation().unwrap(), u64::from(i + 1));
        }
    }
}

// --- auth_keys -----------------------------------------------------------------------------

#[test]
fn updating_the_key_moves_the_generation_and_the_reader_sees_both() {
    let f = fixture();
    {
        let mut idx = Index::open(&f.path).unwrap();
        idx.ensure_auth_keys().unwrap();
    }
    // Rotation by hand, as an operator would; the trigger must fire.
    {
        let c = rusqlite::Connection::open(&f.path).unwrap();
        c.execute(
            "UPDATE auth_keys SET csrf_key = zeroblob(32) WHERE id = 1",
            [],
        )
        .unwrap();
    }
    let mut idx = Index::open(&f.path).unwrap();
    let reader = idx.open_reader().unwrap();
    assert_eq!(reader.auth_generation().unwrap(), 1);
    assert_eq!(reader.csrf_key().unwrap().unwrap().as_bytes(), &[0u8; 32]);
    // A later start keeps that key even though it is all zeros.
    idx.ensure_auth_keys().unwrap();
    assert_eq!(idx.csrf_key().unwrap().unwrap().as_bytes(), &[0u8; 32]);
}

fn corrupt_key(path: &Path, value: &str) {
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch("PRAGMA ignore_check_constraints = ON")
        .unwrap();
    c.execute(
        &format!("INSERT OR REPLACE INTO auth_keys (id, csrf_key) VALUES (1, {value})"),
        [],
    )
    .unwrap();
}

#[test]
fn a_stored_key_of_the_wrong_length_is_an_error_on_every_entry_point_not_a_panic() {
    for value in [
        "zeroblob(31)",
        "zeroblob(33)",
        "zeroblob(0)",
        "zeroblob(4096)",
    ] {
        let f = fixture();
        drop(Index::open(&f.path).unwrap());
        corrupt_key(&f.path, value);
        // An open that refuses the file outright is acceptable too.
        let Ok(mut idx) = Index::open(&f.path) else {
            continue;
        };
        let reader = idx.open_reader().unwrap();
        assert!(
            matches!(reader.csrf_key(), Err(IndexError::CorruptAuthRow { .. })),
            "{value}"
        );
        assert!(
            matches!(idx.csrf_key(), Err(IndexError::CorruptAuthRow { .. })),
            "{value}"
        );
        // ensure_auth_keys must not silently treat the corrupt row as "no key" and must not
        // overwrite it.
        assert!(idx.ensure_auth_keys().is_err(), "{value}");
    }
}

#[test]
fn a_corrupt_key_error_does_not_show_the_stored_bytes() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    corrupt_key(&f.path, "x'5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A5A'");
    let Ok(idx) = Index::open(&f.path) else {
        return;
    };
    let err = idx.csrf_key().unwrap_err();
    let shown = format!("{err} {err:?}");
    assert!(
        !shown.contains("5A") && !shown.contains("5a") && !shown.contains("90"),
        "{shown}"
    );
}

#[test]
fn two_processes_racing_first_start_agree_on_one_key() {
    let f = fixture();
    let mut a = Index::open(&f.path).unwrap();
    assert!(a.csrf_key().unwrap().is_none());
    // Another process creates the key in between (it adds a user too, which is harmless).
    assert!(run_child(&f.path, "bob"));
    a.ensure_auth_keys().unwrap();
    let k1 = *a.csrf_key().unwrap().unwrap().as_bytes();
    drop(a);
    let mut b = Index::open(&f.path).unwrap();
    b.ensure_auth_keys().unwrap();
    assert_eq!(*b.csrf_key().unwrap().unwrap().as_bytes(), k1);
    assert_ne!(k1, [0u8; 32]);
}

#[test]
fn ensure_auth_keys_is_idempotent_and_the_key_is_stable_across_many_restarts() {
    let f = fixture();
    let mut first = None;
    for _ in 0..20 {
        let mut idx = Index::open(&f.path).unwrap();
        idx.ensure_auth_keys().unwrap();
        idx.ensure_auth_keys().unwrap();
        let k = *idx.csrf_key().unwrap().unwrap().as_bytes();
        assert_eq!(*first.get_or_insert(k), k);
        assert_eq!(idx.auth_generation().unwrap(), 0);
    }
}

#[test]
fn random_unavailable_display_and_debug_name_no_secret() {
    let e = IndexError::RandomUnavailable;
    assert!(e.to_string().contains("random"));
    assert_eq!(format!("{e:?}"), "RandomUnavailable");
}
