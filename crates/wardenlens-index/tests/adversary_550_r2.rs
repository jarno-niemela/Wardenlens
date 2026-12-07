//! #550 round-2 adversary: attacks on the shared `/proc/locks` helper (`tests/common`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stdout,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

mod common;
use common::proc_locks::{file_id, holds_lock, locks_union, own_lines_union};

const HOLD_ENV: &str = "WARDENLENS_ADV550R2_HOLD";

/// Child entry: holds a whole-file POSIX write lock on `$HOLD_ENV` until stdin closes.
#[test]
fn adv550r2_child_hold_entry() {
    let Some(path) = std::env::var_os(HOLD_ENV) else {
        return;
    };
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(PathBuf::from(path))
        .unwrap();
    rustix::fs::fcntl_lock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    println!("ADV550R2:ready");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
}

fn spawn_holder(
    path: &Path,
) -> (
    std::process::Child,
    std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "adv550r2_child_hold_entry",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HOLD_ENV, path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let out = child.stdout.take().unwrap();
    let mut lines = std::io::BufReader::new(out).lines();
    loop {
        let l = lines.next().expect("child exited before ready").unwrap();
        if l.contains("ADV550R2:ready") {
            break;
        }
    }
    (child, lines)
}

/// The helper's documented premise: "A lock that is not held is never listed for this process and
/// file". A thread of this process that is *blocked waiting* for a POSIX lock on the file (held by
/// another process) is listed as a `->` waiter line carrying this pid and the file id. This
/// process holds nothing on the file, so `holds_lock` must say no.
#[test]
fn adv550r2_a_blocked_waiter_of_this_process_is_not_a_held_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.db");
    std::fs::write(&path, b"x").unwrap();
    let id = file_id(&path);
    let (mut child, child_out) = spawn_holder(&path);
    let p2 = path.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(p2)
            .unwrap();
        // Blocks (F_SETLKW) until the child exits.
        rustix::fs::fcntl_lock(&f, rustix::fs::FlockOperation::LockExclusive).unwrap();
        rustix::fs::fcntl_lock(&f, rustix::fs::FlockOperation::Unlock).unwrap();
        done_tx.send(()).unwrap();
    });
    // Wait on the condition (the waiter line appears), bounded by count.
    let pid = std::process::id().to_string();
    let mut seen_waiter = false;
    for _ in 0..200_000 {
        let t = std::fs::read_to_string("/proc/locks").unwrap();
        if t.lines().any(|l| {
            l.contains("->")
                && l.split_whitespace().any(|w| w == pid)
                && l.split_whitespace().any(|w| w == id_str(&path))
        }) {
            seen_waiter = true;
            break;
        }
        std::thread::yield_now();
    }
    let held = holds_lock(&id);
    let union = locks_union(&id);
    drop(child.stdin.take());
    child.wait().unwrap();
    drop(child_out);
    done_rx.recv_timeout(Duration::from_secs(60)).unwrap();
    waiter.join().unwrap();
    assert!(seen_waiter, "setup: no waiter line appeared");
    assert!(
        !held,
        "holds_lock reported a lock held while this process only waits for one: {union:?}"
    );
}

fn id_str(path: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).unwrap();
    let dev = m.dev();
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    format!("{major:02x}:{minor:02x}:{}", m.ino())
}

/// Spawns `n` threads taking and dropping POSIX (fcntl) locks on 24 tempfiles each, standing in
/// for other processes on the host changing the lock table. POSIX, so not counted as FLOCK lines.
fn posix_churn(n: usize, stop: &Arc<AtomicBool>) -> Vec<std::thread::JoinHandle<()>> {
    (0..n)
        .map(|_| {
            let stop = Arc::clone(stop);
            std::thread::spawn(move || {
                let files: Vec<_> = (0..24).map(|_| tempfile::tempfile().unwrap()).collect();
                while !stop.load(Ordering::Relaxed) {
                    for f in &files {
                        rustix::fs::fcntl_lock(f, rustix::fs::FlockOperation::LockShared).unwrap();
                    }
                    for f in &files {
                        rustix::fs::fcntl_lock(f, rustix::fs::FlockOperation::Unlock).unwrap();
                    }
                }
            })
        })
        .collect()
}

/// `adversary_550.rs::the_shared_helper_lists_all_two_hundred_held_flocks_across_pages` asserts on
/// the union over several reads, because one read of a multi-page table is not a snapshot. Under
/// lock churn elsewhere (here, in-process threads standing in for the host), that union must still
/// list all 200 held flocks.
#[test]
fn adv550r2_the_union_lists_all_two_hundred_flocks_under_churn() {
    let files: Vec<_> = (0..200).map(|_| tempfile::tempfile().unwrap()).collect();
    for f in &files {
        f.lock().unwrap();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let churn = posix_churn(8, &stop);
    let short = (0..40)
        .filter(|_| own_lines_union("FLOCK").len() != 200)
        .count();
    stop.store(true, Ordering::Relaxed);
    for h in churn {
        h.join().unwrap();
    }
    for f in &files {
        f.unlock().unwrap();
    }
    assert_eq!(short, 0, "{short}/40 unions did not list exactly 200");
}

/// `file_id` matches the kernel's `major:minor:inode` on each filesystem the tests use: the tmpfs
/// temp dir and the cargo target dir (a disk filesystem).
#[test]
fn adv550r2_file_id_matches_on_tmp_and_target_filesystems() {
    for base in [
        std::env::temp_dir(),
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")),
    ] {
        let dir = tempfile::tempdir_in(&base).unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"x").unwrap();
        let id = file_id(&path);
        assert!(!holds_lock(&id), "{base:?}: nothing held yet");
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        rustix::fs::fcntl_lock(&f, rustix::fs::FlockOperation::NonBlockingLockShared).unwrap();
        assert!(holds_lock(&id), "{base:?}: held lock unseen");
        assert_eq!(locks_union(&id).len(), 1, "{base:?}");
        rustix::fs::fcntl_lock(&f, rustix::fs::FlockOperation::Unlock).unwrap();
        assert!(!holds_lock(&id), "{base:?}: released lock still seen");
        assert!(locks_union(&id).is_empty(), "{base:?}");
    }
}
