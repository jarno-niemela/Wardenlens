//! #461 adversary: the #461 retry in `stress_175` lets a shortened file-lock wait through.
//!
//! `stress_175` now retries `Busy { op: "lock index file" }` up to 5 times with no pause, so a
//! regression that cuts the documented [`BUSY_TIMEOUT`] lock wait (5 s) to 100 ms survives it:
//! six 100 ms waits are enough under 8-way contention. The original test killed that mutant.
//!
//! This variant keeps the load-robust retry, but retries a `Busy` only when the open really
//! waited the whole [`BUSY_TIMEOUT`] first. The real clock is only a lower bound on a wait the
//! code itself performs: host load can only lengthen it, so load cannot make this fail. A
//! `Busy` returned before the documented wait ran out is a defect and fails the worker.
//!
//! Same structure as `stress_175`: the binary re-runs itself as the worker, coordinated by
//! stdin pipes, no sleeps.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "stress test: a failed setup step is a test failure"
)]

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::Instant;

use wardenlens_core::camera::CameraId;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::{Timestamp, UnixMs};
use wardenlens_index::{BUSY_TIMEOUT, Index, IndexError};

const BASE: i64 = 1_700_000_000_000;
const WORKERS: usize = 8;
const ROUNDS: i64 = 20;
const DIR_VAR: &str = "WL_STRESS461_DIR";
const ID_VAR: &str = "WL_STRESS461_ID";

fn cam(k: usize) -> CameraId {
    CameraId::new(&format!("c{k}")).unwrap()
}

/// Runs only as a spawned worker; a no-op in a normal test run.
#[test]
fn worker_461() {
    let Ok(dir) = std::env::var(DIR_VAR) else {
        return;
    };
    let id: usize = std::env::var(ID_VAR).unwrap().parse().unwrap();
    let mut sink = Vec::new();
    std::io::stdin().read_to_end(&mut sink).unwrap();
    let path = std::path::Path::new(&dir).join("index.db");
    for round in 0..ROUNDS {
        let mut tries = 0;
        let mut idx = loop {
            let t = Instant::now();
            match Index::open(&path) {
                Ok(idx) => break idx,
                Err(IndexError::Busy {
                    op: "lock index file",
                }) => {
                    let waited = t.elapsed();
                    assert!(
                        waited >= BUSY_TIMEOUT,
                        "worker {id}: lock wait gave up after {waited:?}, before {BUSY_TIMEOUT:?}"
                    );
                    assert!(tries < 5, "worker {id}: 6 full lock waits ran out");
                    tries += 1;
                }
                Err(e) => panic!("worker {id} open: {e:?}"),
            }
        };
        let rec = SegmentRecord::new(
            cam(id),
            UnixMs::new(BASE + round * 10_000).unwrap(),
            1000,
            10,
            1,
        );
        idx.insert(&rec, Tier::Hot).unwrap();
    }
}

#[test]
fn a_busy_open_under_contention_has_waited_the_full_lock_timeout() {
    if std::env::var(DIR_VAR).is_ok() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut children = Vec::new();
    for id in 0..WORKERS {
        children.push(
            Command::new(&exe)
                .args(["--exact", "worker_461", "--nocapture", "--test-threads=1"])
                .env(DIR_VAR, dir.path())
                .env(ID_VAR, id.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    for c in &mut children {
        drop(c.stdin.take());
    }
    for (id, c) in children.into_iter().enumerate() {
        let out = c.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "worker {id} failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let idx = Index::open(&dir.path().join("index.db")).unwrap();
    for id in 0..WORKERS {
        let page = idx
            .list(
                &cam(id),
                Timestamp::from_unix_millis(0),
                Timestamp::from_unix_millis(i64::MAX),
                1000,
                None,
            )
            .unwrap();
        assert_eq!(
            i64::try_from(page.items.len()).unwrap(),
            ROUNDS,
            "worker {id}"
        );
    }
}
