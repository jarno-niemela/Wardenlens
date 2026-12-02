//! Adversarial tests for #434 round 2 (PR #455 at 54948fb): every path that could close a
//! descriptor of the index inode while a SQLite connection is live, the reader opened but never
//! read before the `Index` drops, threads, and the state a reader-last close leaves behind.
//! Synthetic data on temp databases only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use wardenlens_core::auth_store::NewUser;
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, Username};
use wardenlens_index::{Index, IndexError};

const T0: i64 = 1_700_000_000_000;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";
const CHILD_PATH: &str = "WARDENLENS_ADV434R2_CHILD_PATH";
const CHILD_NAME: &str = "WARDENLENS_ADV434R2_CHILD_NAME";
const CHILD_EXCLUSIVE: &str = "WARDENLENS_ADV434R2_CHILD_EXCLUSIVE";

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

/// `/proc/locks` in **one** `read(2)`. `std::fs::read_to_string` reads a proc file in several
/// calls (a small probe first), and the `seq_file` restarts its walk of the global lock list on each
/// call, so a lock taken or released by any process in between duplicates or hides a line.
fn proc_locks() -> String {
    use std::io::Read;
    let mut buf = vec![0u8; 1 << 20];
    let n = std::fs::File::open("/proc/locks")
        .unwrap()
        .read(&mut buf)
        .unwrap();
    buf.truncate(n);
    String::from_utf8(buf).unwrap()
}

/// The POSIX (fcntl) locks this process holds on inode `ino`, from `/proc/locks`.
fn posix_locks_on(ino: u64) -> Vec<String> {
    let pid = std::process::id().to_string();
    let suffix = format!(":{ino}");
    proc_locks()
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

fn wait_child(mut child: std::process::Child) -> std::process::ExitStatus {
    // Hang guard only.
    let (tx, rx) = mpsc::channel();
    let id = child.id();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(status) => status.unwrap(),
        Err(e) => panic!("child {id} hung: {e}"),
    }
}

/// Another process: `Index::open`, add a user, drop.
fn run_child(path: &Path, name: &str) -> bool {
    let exe = std::env::current_exe().unwrap();
    let child = std::process::Command::new(exe)
        .args(["--exact", "child_opens_adds_and_closes", "--test-threads=1"])
        .env(CHILD_PATH, path)
        .env(CHILD_NAME, name)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_child(child).success()
}

/// Another process tries SQLite's exclusive locking mode and a write; `true` when it committed
/// (which every live shared lock of ours must prevent).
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

#[test]
fn child_exclusive_writer() {
    let Some(path) = std::env::var_os(CHILD_EXCLUSIVE) else {
        return;
    };
    let c = rusqlite::Connection::open(Path::new(&path)).unwrap();
    c.busy_timeout(Duration::from_millis(200)).unwrap();
    c.execute_batch("PRAGMA locking_mode = EXCLUSIVE").unwrap();
    let r = c.execute_batch(&format!(
        "BEGIN EXCLUSIVE; INSERT INTO users (name, role, password_hash, created_at_ms, \
         password_changed_at_ms) VALUES ('mallory', 2, '{HASH}', {T0}, {T0}); COMMIT"
    ));
    let mut out = std::io::stdout();
    std::io::Write::write_all(&mut out, format!("EXCL={r:?}\n").as_bytes()).unwrap();
    drop(c);
}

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

fn names(r: &wardenlens_index::IndexReader) -> Vec<String> {
    r.list_users()
        .unwrap()
        .into_iter()
        .map(|u| u.name.as_str().to_owned())
        .collect()
}

// --- error paths of open_reader must not cost the Index its locks ----------------------------

#[test]
fn a_refused_reader_open_keeps_the_index_posix_lock() {
    // Each refusal happens after SQLite opened (and then closes) its own descriptor of the inode.
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    let before = posix_locks_on(ino);
    assert!(!before.is_empty(), "a WAL connection holds a shared lock");
    // 1. A stray -journal: refused after the SQLite open.
    let journal = f.path.with_file_name("index.db-journal");
    std::fs::write(&journal, b"x").unwrap();
    std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(idx.open_reader(), Err(IndexError::PendingJournal)));
    std::fs::remove_file(&journal).unwrap();
    assert_eq!(posix_locks_on(ino), before, "after the -journal refusal");
    // 2. An insecure -shm: refused after the SQLite open.
    let shm = f.path.with_file_name("index.db-shm");
    let mode = std::fs::metadata(&shm).unwrap().permissions().mode() & 0o777;
    std::fs::set_permissions(&shm, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(idx.open_reader().is_err());
    std::fs::set_permissions(&shm, std::fs::Permissions::from_mode(mode)).unwrap();
    assert_eq!(posix_locks_on(ino), before, "after the -shm refusal");
    // 3. A symlink at the path: SQLite's NOFOLLOW refuses (no descriptor of the inode at all).
    let real = f.path.with_file_name("real.db");
    std::fs::hard_link(&f.path, &real).unwrap();
    std::fs::remove_file(&f.path).unwrap();
    std::os::unix::fs::symlink(&real, &f.path).unwrap();
    assert!(idx.open_reader().is_err());
    std::fs::remove_file(&f.path).unwrap();
    std::fs::rename(&real, &f.path).unwrap();
    assert_eq!(posix_locks_on(ino), before, "after the symlink refusal");
    // The consequence that matters: another process still cannot take the file.
    assert!(!child_exclusive_write(&f.path));
    // And the main handle and a fresh reader still work.
    add(&mut idx, "bob");
    assert_eq!(names(&idx.open_reader().unwrap()), ["alice", "bob"]);
}

#[test]
fn refused_opens_by_any_name_keep_a_lone_readers_lock() {
    // Only the reader is left; every way of naming the inode in this process is refused before a
    // descriptor is opened, so the reader's shared lock stays.
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    let reader = idx.open_reader().unwrap();
    assert_eq!(names(&reader), ["alice"]);
    drop(idx);
    let before = posix_locks_on(ino);
    assert!(!before.is_empty(), "a WAL connection holds a shared lock");
    let dir = f.path.parent().unwrap();
    let link = dir.join("alias.db");
    std::os::unix::fs::symlink(&f.path, &link).unwrap();
    let dotted = dir.join(".").join("index.db");
    let names_of_it: Vec<PathBuf> = vec![
        f.path.clone(),
        dotted,
        link.clone(),
        dir.join("index.db-wal"),
        dir.join("index.db-shm"),
        dir.join("index.db-journal"),
    ];
    for p in &names_of_it {
        let rw = Index::open(p);
        assert!(rw.is_err(), "{p:?} opened read-write");
        let ro = Index::open_read_only(p);
        assert!(ro.is_err(), "{p:?} opened read-only");
        assert_eq!(posix_locks_on(ino), before, "after {p:?}");
    }
    std::fs::remove_file(&link).unwrap();
    assert!(!child_exclusive_write(&f.path));
    assert_eq!(names(&reader), ["alice"]);
}

// --- a reader that has not read yet when the Index drops ------------------------------------

#[test]
fn a_reader_that_never_read_before_the_index_dropped_stays_current() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let reader = idx.open_reader().unwrap();
    // No read: the reader holds no SQLite lock, so the Index's close may checkpoint.
    drop(idx);
    assert_eq!(names(&reader), ["alice"]);
    assert!(run_child(&f.path, "bob"));
    assert_eq!(names(&reader), ["alice", "bob"]);
    assert_eq!(reader.auth_generation().unwrap(), 2);
    assert!(run_child(&f.path, "carol"));
    assert_eq!(names(&reader), ["alice", "bob", "carol"]);
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    assert!(!posix_locks_on(ino).is_empty(), "WAL reader holds its lock");
    assert!(!child_exclusive_write(&f.path));
    assert_eq!(names(&reader), ["alice", "bob", "carol"]);
    drop(reader);
    let idx = Index::open(&f.path).unwrap();
    assert_eq!(idx.list_users().unwrap().len(), 3);
}

#[test]
fn a_reader_left_last_leaves_a_file_every_open_accepts_with_the_data_intact() {
    for cycle in 0..5 {
        let f = fixture();
        let mut idx = Index::open(&f.path).unwrap();
        idx.ensure_auth_keys().unwrap();
        add(&mut idx, "alice");
        let key = *idx.csrf_key().unwrap().unwrap().as_bytes();
        let reader = idx.open_reader().unwrap();
        assert_eq!(names(&reader), ["alice"]);
        drop(idx);
        // NO_CKPT_ON_CLOSE on the last (read-only) connection: the -wal stays.
        drop(reader);
        // The read-only open (import dry run) must accept the leftover -wal and -shm.
        let ro = Index::open_read_only(&f.path);
        assert!(ro.is_ok(), "cycle {cycle}: {ro:?}");
        drop(ro);
        let mut idx = Index::open(&f.path).unwrap();
        assert_eq!(idx.list_users().unwrap().len(), 1, "cycle {cycle}");
        assert_eq!(*idx.csrf_key().unwrap().unwrap().as_bytes(), key);
        idx.ensure_auth_keys().unwrap();
        assert_eq!(*idx.csrf_key().unwrap().unwrap().as_bytes(), key);
        add(&mut idx, "bob");
        let r = idx.open_reader().unwrap();
        assert_eq!(names(&r), ["alice", "bob"]);
    }
}

// --- threads -----------------------------------------------------------------------------

#[test]
fn a_reader_on_another_thread_sees_each_commit_and_survives_the_index_drop() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let reader = idx.open_reader().unwrap();
    let ino = std::fs::metadata(&f.path).unwrap().ino();
    let (to_reader, from_main) = mpsc::channel::<Option<u64>>();
    let (to_main, from_reader) = mpsc::channel::<(u64, usize)>();
    let t = std::thread::spawn(move || {
        while let Ok(step) = from_main.recv() {
            let g = reader.auth_generation().unwrap();
            let n = reader.list_users().unwrap().len();
            to_main.send((g, n)).unwrap();
            if step.is_none() {
                break;
            }
        }
        reader
    });
    let hang = Duration::from_secs(60);
    for i in 1..=20u64 {
        add(&mut idx, &format!("u{i}"));
        to_reader.send(Some(i)).unwrap();
        let (g, n) = from_reader.recv_timeout(hang).unwrap();
        assert_eq!((g, n), (i, usize::try_from(i).unwrap()));
    }
    drop(idx);
    to_reader.send(Some(0)).unwrap();
    assert_eq!(from_reader.recv_timeout(hang).unwrap(), (20, 20));
    assert!(!posix_locks_on(ino).is_empty(), "the reader keeps its lock");
    assert!(!child_exclusive_write(&f.path));
    assert!(run_child(&f.path, "late"));
    to_reader.send(None).unwrap();
    assert_eq!(from_reader.recv_timeout(hang).unwrap(), (21, 21));
    let reader = t.join().unwrap();
    drop(reader);
    assert_eq!(
        Index::open(&f.path).unwrap().list_users().unwrap().len(),
        21
    );
}

#[test]
fn readers_dropped_on_many_threads_at_once_release_the_registry_exactly_once() {
    for _ in 0..10 {
        let f = fixture();
        let mut idx = Index::open(&f.path).unwrap();
        add(&mut idx, "alice");
        let readers: Vec<_> = (0..6).map(|_| idx.open_reader().unwrap()).collect();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(readers.len() + 1));
        let threads: Vec<_> = readers
            .into_iter()
            .map(|r| {
                let b = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    assert_eq!(r.list_users().unwrap().len(), 1);
                    b.wait();
                    drop(r);
                })
            })
            .collect();
        barrier.wait();
        drop(idx);
        for t in threads {
            t.join().unwrap();
        }
        let idx = Index::open(&f.path).unwrap();
        assert_eq!(idx.list_users().unwrap().len(), 1);
    }
}

// --- a long-lived idle reader must not pin the WAL ----------------------------------------

#[test]
fn an_idle_reader_does_not_stop_the_wal_from_being_reused() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let reader = idx.open_reader().unwrap();
    let wal = f.path.with_file_name("index.db-wal");
    let mut max_len = 0;
    for i in 0..1500u32 {
        // Add then delete (the user table is capped): two auth commits per step.
        add(&mut idx, "churn");
        idx.delete_user(&Username::parse("churn").unwrap()).unwrap();
        if i % 50 == 0 {
            assert_eq!(reader.auth_generation().unwrap(), u64::from(2 * i + 2));
        }
        max_len = max_len.max(std::fs::metadata(&wal).unwrap().len());
    }
    // 1000-page auto-checkpoint and restart: a pinned WAL would keep growing past it.
    assert!(max_len < 16 * 1024 * 1024, "-wal grew to {max_len}");
    let final_len = std::fs::metadata(&wal).unwrap().len();
    assert!(final_len <= 8 * 1024 * 1024, "-wal at {final_len}");
    assert!(reader.list_users().unwrap().is_empty());
}

// --- ensure_auth_keys next to a live reader -----------------------------------------------

#[test]
fn ensure_auth_keys_with_a_live_reader_creates_one_key_and_no_generation_move() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let reader = idx.open_reader().unwrap();
    assert!(reader.csrf_key().unwrap().is_none());
    let g = reader.auth_generation().unwrap();
    idx.ensure_auth_keys().unwrap();
    let k = *reader.csrf_key().unwrap().unwrap().as_bytes();
    assert_eq!(reader.auth_generation().unwrap(), g);
    idx.ensure_auth_keys().unwrap();
    assert_eq!(*reader.csrf_key().unwrap().unwrap().as_bytes(), k);
    drop(idx);
    // The key outlives the Index on the reader.
    assert_eq!(*reader.csrf_key().unwrap().unwrap().as_bytes(), k);
}

// --- a second name of the same inode in another directory ----------------------------------

#[test]
fn a_reader_through_a_hard_link_in_a_swapped_directory_never_serves_stale_rows() {
    // The path names the same inode (identity matches), but its sidecars are another
    // directory's: the second-name hazard `Index::open` refuses with `HardLinkedIndex` (#145).
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    add(&mut idx, "alice");
    let dir = f.path.parent().unwrap().to_path_buf();
    let moved = dir.with_extension("moved");
    std::fs::rename(&dir, &moved).unwrap();
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::hard_link(moved.join("index.db"), &f.path).unwrap();
    let outcome = match idx.open_reader() {
        Err(_) => None,
        Ok(r) => {
            add(&mut idx, "bob");
            Some((
                r.list_users().map(|u| u.len()),
                r.auth_generation(),
                idx.list_users().unwrap().len(),
            ))
        }
    };
    drop(idx);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::rename(&moved, &dir).unwrap();
    if let Some((seen, generation, truth)) = outcome {
        assert!(
            seen.as_ref().map_or(true, |n| *n == truth),
            "reader saw {seen:?} users at generation {generation:?}; the index has {truth}"
        );
    }
}

#[test]
fn a_missing_generation_row_is_an_error_on_both_handles_not_a_panic_or_zero() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    {
        let c = rusqlite::Connection::open(&f.path).unwrap();
        c.execute_batch("DELETE FROM auth_generation").unwrap();
    }
    let Ok(idx) = Index::open(&f.path) else {
        return;
    };
    let reader = idx.open_reader().unwrap();
    assert!(reader.auth_generation().is_err());
    assert!(idx.auth_generation().is_err());
}
