//! Adversary round 3 (#420): `Index::with_busy_timeout`, the public scoped setter, at the edges
//! of what SQLite's `sqlite3_busy_timeout(int ms)` can hold. Synthetic data only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::os::unix::fs::PermissionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use wardenlens_index::Index;

fn open() -> (tempfile::TempDir, Index) {
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let index = Index::open(&d.path().join("index.db")).unwrap();
    (d, index)
}

/// The largest busy timeout SQLite takes: `int` milliseconds.
fn i32_max_ms() -> Duration {
    Duration::from_millis(u64::try_from(i32::MAX).unwrap())
}

/// ERR-1 and the doc's own `# Errors` ("`IndexError::Sqlite` when the timeout cannot be set;
/// `f` is then not run"): a timeout that does not fit SQLite's `int` milliseconds must be an
/// error, never a panic of the public API.
fn assert_rejected_without_panic(timeout: Duration) {
    let (_d, mut index) = open();
    let mut ran = false;
    let out = catch_unwind(AssertUnwindSafe(|| {
        index.with_busy_timeout(timeout, |_| ran = true).is_err()
    }));
    assert!(
        matches!(out, Ok(true)),
        "with_busy_timeout({timeout:?}) must return Err without panicking; got {}",
        match out {
            Ok(false) => "Ok",
            Ok(true) => "Err",
            Err(_) => "a panic",
        }
    );
    assert!(!ran, "f must not run when the timeout cannot be set");
}

#[test]
fn r3_with_busy_timeout_of_duration_max_is_an_error_not_a_panic() {
    assert_rejected_without_panic(Duration::MAX);
}

#[test]
fn r3_with_busy_timeout_one_ms_past_sqlite_int_is_an_error_not_a_panic() {
    assert_rejected_without_panic(i32_max_ms() + Duration::from_millis(1));
}

/// The boundary itself is accepted, and the scope ends with the index still usable.
#[test]
fn r3_with_busy_timeout_at_sqlite_int_max_is_accepted() {
    let (_d, mut index) = open();
    let out = index.with_busy_timeout(i32_max_ms(), |i| i.list_tokens().is_ok());
    assert!(matches!(out, Ok(true)));
    assert!(index.list_tokens().is_ok());
}

/// A panic inside the scope unwinds through the restore; the index answers afterwards.
#[test]
fn r3_a_panic_inside_the_scope_leaves_the_index_usable() {
    let (_d, mut index) = open();
    let out = catch_unwind(AssertUnwindSafe(|| {
        index.with_busy_timeout(Duration::from_millis(500), |_| -> () {
            panic!("on purpose");
        })
    }));
    assert!(out.is_err());
    assert!(index.list_tokens().is_ok());
}
