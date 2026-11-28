//! Adversary for #260: an opener must never call a sound index damaged because its lock-free
//! read of the main file overlapped another process's checkpoint, **under sustained load**: a
//! writer that keeps the index open and commits in a loop while the main file is checkpointed
//! over and over.
//!
//! **Only `open_commit_close_churn_never_yields_a_damage_verdict` catches the race** (it fails
//! without the fix); the `smoke_*` tests are load smoke tests that pass even without it at the
//! iteration counts that fit the gate, and the `#[ignore]`d TRUNCATE tests are the out-of-contract
//! residual (#262).
//!
//! The test binary re-runs itself as the worker (`WL260_MODE` selects the role). Workers start
//! together on a stdin barrier and run a fixed number of iterations; no sleeps.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "adversarial stress test: a failed setup step is a test failure"
)]
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the worker reports to its parent process on stdout, the test its log on stderr"
)]
#![allow(
    clippy::too_many_lines,
    reason = "the worker is one flat role dispatch of a stress harness"
)]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::format_push_string,
    clippy::doc_markdown,
    reason = "test: small bounded counters and diagnostics text"
)]
#![allow(
    clippy::similar_names,
    reason = "reads and writes counters of one stress run"
)]

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use wardenlens_core::camera::CameraId;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{Index, IndexError};

const BASE: i64 = 1_700_000_000_000;
const MODE: &str = "WL260_MODE";
const DIR: &str = "WL260_DIR";
const ID: &str = "WL260_ID";
const N: &str = "WL260_N";

fn barrier() {
    let mut sink = Vec::new();
    std::io::stdin().read_to_end(&mut sink).unwrap();
}

fn db(dir: &str) -> PathBuf {
    Path::new(dir).join("index.db")
}

/// What the user would be told to "restore a backup" for.
fn is_content(e: &IndexError) -> bool {
    matches!(
        e,
        IndexError::Damaged
            | IndexError::NotAnIndex
            | IndexError::UnexpectedSchema
            | IndexError::WrongApplicationId { .. }
            | IndexError::InvalidWal
            | IndexError::ForeignWal
            | IndexError::InvalidSchemaVersion { .. }
            | IndexError::SchemaTooNew { .. }
    ) || e.to_string().contains("damaged")
}

/// The worker roles; a no-op in a normal run.
#[test]
fn worker() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    let dir = std::env::var(DIR).unwrap();
    let id: i64 = std::env::var(ID).unwrap().parse().unwrap();
    let n: i64 = std::env::var(N).unwrap().parse().unwrap();
    let path = db(&dir);
    barrier();
    match mode.as_str() {
        // Keeps the index open for its whole life and commits `n` rows: autocheckpoints run
        // while the `-wal` stays, and the file never settles.
        "writer" => {
            // Busy (the openers hold the flock) is transient: retry.
            let mut idx = loop {
                match Index::open(&path) {
                    Ok(idx) => break idx,
                    Err(e) if e.is_transient() => {}
                    Err(e) => panic!("writer open: {e:?}"),
                }
            };
            println!("WRITER-OPEN");
            let cam = CameraId::new(&format!("w{id}")).unwrap();
            for k in 0..n {
                let rec = SegmentRecord::new(
                    cam.clone(),
                    UnixMs::new(BASE + k * 10_000).unwrap(),
                    1000,
                    10,
                    1,
                );
                loop {
                    match idx.insert(&rec, Tier::Hot) {
                        Ok(_) => break,
                        Err(e) if e.is_transient() => {}
                        Err(e) => panic!("writer insert: {e:?}"),
                    }
                }
            }
        }
        // Opens and drops the index `n` times; prints every refusal.
        "opener" => {
            let mut content = 0;
            for _ in 0..n {
                match Index::open(&path) {
                    Ok(idx) => drop(idx),
                    Err(e) => {
                        println!("OPEN-ERR {e:?} :: {e}");
                        if is_content(&e) {
                            content += 1;
                        }
                    }
                }
            }
            println!("CONTENT {content}");
        }
        // Opens, commits one row and closes `n` times: every close may be the last one, which
        // checkpoints the main file and deletes the sidecars under the other workers.
        "churn" => {
            let mut content = 0;
            let cam = CameraId::new(&format!("c{id}")).unwrap();
            for k in 0..n {
                match Index::open(&path) {
                    Ok(mut idx) => {
                        let rec = SegmentRecord::new(
                            cam.clone(),
                            UnixMs::new(BASE + k * 10_000).unwrap(),
                            1000,
                            10,
                            1,
                        );
                        if let Err(e) = idx.insert(&rec, Tier::Hot) {
                            println!("INSERT-ERR {e:?}");
                            if is_content(&e) {
                                content += 1;
                            }
                        }
                    }
                    Err(e) => {
                        println!("OPEN-ERR {e:?} :: {e}");
                        if is_content(&e) {
                            content += 1;
                        }
                    }
                }
            }
            println!("CONTENT {content}");
        }
        "reader" => {
            let mut content = 0;
            for _ in 0..n {
                match Index::open_read_only(&path) {
                    Ok(idx) => drop(idx),
                    Err(e) => {
                        println!("RO-ERR {e:?} :: {e}");
                        if is_content(&e) {
                            content += 1;
                        }
                    }
                }
            }
            println!("CONTENT {content}");
        }
        other => panic!("unknown mode {other}"),
    }
}

fn spawn(dir: &Path, mode: &str, id: usize, n: u64) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "worker", "--nocapture", "--test-threads=1"])
        .env(MODE, mode)
        .env(DIR, dir)
        .env(ID, id.to_string())
        .env(N, n.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("wl-adv260-")
        .tempdir()
        .unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Populates the index so integrity_check has several pages to read.
fn seed(path: &Path, rows: i64) {
    let mut idx = Index::open(path).unwrap();
    let cam = CameraId::new("seed").unwrap();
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
}

thread_local! {
    static CHURNERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn churners() -> usize {
    CHURNERS.with(std::cell::Cell::get)
}

struct Run {
    content_verdicts: u64,
    log: String,
}

/// Runs writers and openers together; `checkpoint` adds a raw connection in this process that
/// runs `wal_checkpoint(mode)` in a loop until the workers are done.
fn run(
    writers: usize,
    writes: u64,
    openers: usize,
    readers: usize,
    opens: u64,
    checkpoint: Option<&'static str>,
) -> Run {
    let dir = private_dir();
    let path = dir.path().join("index.db");
    seed(&path, 400);
    let mut children = Vec::new();
    for i in 0..writers {
        children.push(("writer", spawn(dir.path(), "writer", i, writes)));
    }
    for i in 0..openers {
        children.push(("opener", spawn(dir.path(), "opener", i, opens)));
    }
    for i in 0..readers {
        children.push(("reader", spawn(dir.path(), "reader", i, opens)));
    }
    for i in 0..churners() {
        children.push(("churn", spawn(dir.path(), "churn", i, opens)));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let ckpts = Arc::new(AtomicU64::new(0));
    let ck = checkpoint.map(|mode| {
        let stop = Arc::clone(&stop);
        let ckpts = Arc::clone(&ckpts);
        let p = path.clone();
        std::thread::spawn(move || {
            let c = rusqlite::Connection::open(&p).unwrap();
            c.busy_timeout(std::time::Duration::ZERO).unwrap();
            let sql = format!("PRAGMA wal_checkpoint({mode})");
            let wal = p.with_file_name("index.db-wal");
            while !stop.load(Ordering::Relaxed) {
                // Checkpoint each time the writer has committed something, no more often: the
                // writer is never starved, and the main file is rewritten once per commit.
                if std::fs::metadata(&wal).map_or(0, |m| m.len()) == 0 {
                    std::thread::yield_now();
                    continue;
                }
                let _ = c.query_row(&sql, [], |_| Ok(()));
                ckpts.fetch_add(1, Ordering::Relaxed);
            }
        })
    });
    for (_, c) in &mut children {
        drop(c.stdin.take());
    }
    let mut log = String::new();
    let mut content_verdicts = 0;
    for (role, c) in children {
        let out = c.wait_with_output().unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        for line in so.lines() {
            if let Some(n) = line.strip_prefix("CONTENT ") {
                content_verdicts += n.trim().parse::<u64>().unwrap();
            } else if line.contains("-ERR ") {
                log.push_str(role);
                log.push(' ');
                log.push_str(line);
                log.push('\n');
            }
        }
        assert!(
            out.status.success(),
            "{role} failed:\n{so}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    stop.store(true, Ordering::Relaxed);
    if let Some(h) = ck {
        h.join().unwrap();
    }
    log.push_str(&format!("checkpoints: {}\n", ckpts.load(Ordering::Relaxed)));
    // The index is sound afterwards: a real damage verdict would be stable.
    drop(Index::open(&path).unwrap());
    Run {
        content_verdicts,
        log,
    }
}

/// Production shape: a service-like writer keeps the index open and commits continuously
/// (autocheckpoints rewrite the main file under the `-wal`), while short-lived openers (token
/// create) open and close. No opener may be told the index is damaged.
#[test]
fn smoke_sustained_writer_with_autocheckpoints_never_yields_a_damage_verdict() {
    if std::env::var(MODE).is_ok() {
        return;
    }
    let r = run(2, 3000, 6, 0, 60, None);
    assert_eq!(r.content_verdicts, 0, "{}", r.log);
}

/// The same with read-only openers (`open_read_only`), which share the retry.
#[test]
fn smoke_sustained_writer_never_makes_a_read_only_open_report_damage() {
    if std::env::var(MODE).is_ok() {
        return;
    }
    let r = run(2, 3000, 0, 6, 60, None);
    assert_eq!(r.content_verdicts, 0, "{}", r.log);
}

/// Sustained checkpoint load: another connection (any SQLite client of the file, e.g. a backup
/// or `sqlite3` CLI, or a future maintenance task) runs `wal_checkpoint(TRUNCATE)` in a loop while
/// a writer commits. The `-wal` is then mostly empty, so openers take the lock-free `immutable=1`
/// path and read a main file that is being written over and over: three torn reads in a row are
/// possible and the user is told to restore a backup.
#[test]
#[ignore = "outside the ADR 0005 contract (a foreign SQLite client checkpoints with TRUNCATE); reaches a false Damaged rarely, so it would flake; out of contract residual; #262"]
fn truncate_checkpoint_loop_never_yields_a_damage_verdict() {
    if std::env::var(MODE).is_ok() {
        return;
    }
    let r = run(1, 6000, 8, 0, 300, Some("TRUNCATE"));
    eprintln!("{}", r.log);
    assert_eq!(r.content_verdicts, 0, "{}", r.log);
}

/// The same for `open_read_only`.
#[test]
#[ignore = "outside the ADR 0005 contract (a foreign SQLite client checkpoints with TRUNCATE); reaches a false Damaged rarely, so it would flake; out of contract residual; #262"]
fn truncate_checkpoint_loop_never_makes_a_read_only_open_report_damage() {
    if std::env::var(MODE).is_ok() {
        return;
    }
    let r = run(1, 6000, 0, 8, 300, Some("TRUNCATE"));
    assert_eq!(r.content_verdicts, 0, "{}", r.log);
}

/// PASSIVE checkpoints in a loop (what autocheckpoint does, but continuously): the `-wal` stays
/// non-empty, so the `-wal` probe path is attacked.
#[test]
fn smoke_passive_checkpoint_loop_never_yields_a_damage_verdict() {
    if std::env::var(MODE).is_ok() {
        return;
    }
    let r = run(1, 4000, 6, 2, 80, Some("PASSIVE"));
    assert_eq!(r.content_verdicts, 0, "{}", r.log);
}

/// Production shape without any foreign connection: token-create-like processes open, commit
/// and close in a loop (each close may checkpoint and delete the sidecars) while openers and
/// read-only openers judge the file.
#[test]
fn open_commit_close_churn_never_yields_a_damage_verdict() {
    if std::env::var(MODE).is_ok() {
        return;
    }
    CHURNERS.with(|c| c.set(8));
    let r = run(0, 0, 3, 3, 60, None);
    eprintln!("{}", r.log);
    assert_eq!(r.content_verdicts, 0, "{}", r.log);
}
