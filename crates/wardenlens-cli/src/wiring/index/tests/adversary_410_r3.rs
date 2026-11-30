//! Adversary round 3 (#410): fresh structural evasions of the SEC-10 grep test.
//!
//! `check_index_source` is strict for `wiring/index.rs`, but every other `wiring/` source gets
//! only the 40-character "receiver named index" heuristic for `.lock()`. A child module of
//! `wiring::index` (as `index/timed.rs` already is) sees the private `SharedIndex::index` field,
//! so a new request-path port written there can take the bare lock through an ordinarily named
//! binding.
//!
//! `other_source_rejected` is a byte-for-byte copy of the `else` branch of
//! `a_bare_lock_on_the_shared_index_appears_only_in_the_sanctioned_places` (that branch is inline
//! in the `#[test]`, so it cannot be called); if the branch is refactored into a function, call
//! that instead.

use super::*;

fn current() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs")).unwrap()
}

fn index_rejected(text: &str) -> bool {
    let text = text.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text)).is_err()
}

/// Copy of the non-`index.rs` branch of the real grep test.
fn other_source_rejected(path: &str, text: &str) -> bool {
    let (path, text) = (path.to_owned(), text.to_owned());
    std::panic::catch_unwind(move || {
        let code = code_only(&text);
        assert!(
            !code.contains("lock_background"),
            "{path} calls the background lock"
        );
        check_banned(&path, &code, path.ends_with("index/timed.rs"), false);
        for (at, _) in code.match_indices(".lock()") {
            let receiver = code[..at]
                .chars()
                .rev()
                .take(40)
                .collect::<String>()
                .to_lowercase();
            assert!(
                !receiver.contains("xedni"),
                "{path}: a lock on something named index: {}",
                &code[at.saturating_sub(40)..at + 7]
            );
        }
    })
    .is_err()
}

/// Control: the r1 receiver-named-index shape in a child module is caught.
#[test]
fn control_a_child_module_locking_a_binding_named_index_is_rejected() {
    let child = "use std::sync::{Arc, PoisonError};
use super::SharedIndex;

impl SharedIndex {
    pub(crate) async fn events(&self) -> Option<usize> {
        let index = Arc::clone(&self.index);
        tokio::task::spawn_blocking(move || index.lock().map(|_| 0).ok()).await.ok().flatten()
    }
}
";
    assert!(other_source_rejected(
        "crates/wardenlens-cli/src/wiring/index/events.rs",
        child
    ));
}

/// A new request-path port in a child module of `wiring::index`, in the pre-fix shape (no
/// permit, no deadline, bare lock on the blocking pool), with the clone bound to `db` as in
/// round 1's split-line fixture. Idiomatic code; the grep test must fail on it (ticket AC 2:
/// "a grep test fails if a bare `lock()` appears in wiring/ outside the helper and the
/// background tasks").
#[test]
fn a_bare_lock_in_a_child_module_of_index_through_a_renamed_binding_is_rejected() {
    let child = "//! Event lookups for the API.

use std::sync::{Arc, PoisonError};

use wardenlens_core::storage::SegmentIndex;

use super::SharedIndex;

impl SharedIndex {
    pub(crate) async fn latest_for(&self, camera: CameraId) -> Result<Option<UnixMs>, ()> {
        let db = Arc::clone(&self.index);
        tokio::task::spawn_blocking(move || {
            let guard = db.lock().unwrap_or_else(PoisonError::into_inner);
            guard.latest_started_at(&camera).map_err(|_| ())
        })
        .await
        .map_err(|_| ())?
    }
}
";
    assert!(other_source_rejected(
        "crates/wardenlens-cli/src/wiring/index/events.rs",
        child
    ));
}

/// The same with the binding named after its role: the receiver window holds no "index".
#[test]
fn a_bare_lock_in_a_child_module_with_the_clone_on_its_own_line_is_rejected() {
    let child = "use std::sync::{Arc, PoisonError};

use super::SharedIndex;

impl SharedIndex {
    pub(crate) async fn count(&self) -> usize {
        let shared = Arc::clone(&self.index);
        let rows = tokio::task::spawn_blocking(move || {
            let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.bytes_by_tier().map(|_| 1).unwrap_or(0)
        });
        rows.await.unwrap_or(0)
    }
}
";
    assert!(other_source_rejected(
        "crates/wardenlens-cli/src/wiring/index/events.rs",
        child
    ));
}

/// The timed lock imported under another name in a child module: a timed lock with no permit.
#[test]
fn an_aliased_timed_lock_in_a_child_module_is_rejected() {
    let child = "use super::timed::{lock_until as wait_for, RealClock, ThreadSleeper};
use super::{READ_DEADLINE, SharedIndex};

impl SharedIndex {
    pub(crate) fn quick_count(&self) -> usize {
        let clock = RealClock::new();
        wait_for(&self.index, READ_DEADLINE, &clock, &ThreadSleeper)
            .map(|g| g.bytes_by_tier().map(|_| 1).unwrap_or(0))
            .unwrap_or(0)
    }
}
";
    assert!(other_source_rejected(
        "crates/wardenlens-cli/src/wiring/index/events.rs",
        child
    ));
}

/// In `index.rs` itself: a raw identifier `r#lock` is the same call as `.lock()`.
#[test]
fn a_raw_identifier_lock_in_index_rs_is_rejected() {
    let src = current().replacen(
        "    /// The one helper of every request-path index closure",
        "    fn quick(&self) -> MutexGuard<'_, Index> {\n        self.index.r#lock().unwrap_or_else(PoisonError::into_inner)\n    }\n\n    /// The one helper of every request-path index closure",
        1,
    );
    assert!(index_rejected(&src));
}

/// In `index.rs` itself: a block comment between `.lock` and `()` (block comments are kept).
#[test]
fn a_block_comment_inside_the_lock_call_in_index_rs_is_rejected() {
    let src = current().replacen(
        "    /// The one helper of every request-path index closure",
        "    fn quick(&self) -> MutexGuard<'_, Index> {\n        self.index.lock /* fast */ ().unwrap_or_else(PoisonError::into_inner)\n    }\n\n    /// The one helper of every request-path index closure",
        1,
    );
    assert!(index_rejected(&src));
}

/// Proof that the child-module fixture is valid Rust: the same body, compiled here (this module
/// is a descendant of `wiring::index`, as `wiring/index/events.rs` would be), and it reads the
/// index through the bare lock with no permit while the helper's permits are all taken.
mod child_compiles {
    use std::sync::{Arc, PoisonError};

    use wardenlens_core::camera::CameraId;
    use wardenlens_core::storage::SegmentIndex;
    use wardenlens_core::time::UnixMs;

    use crate::wiring::index::SharedIndex;

    impl SharedIndex {
        pub(super) async fn latest_for(&self, camera: CameraId) -> Result<Option<UnixMs>, ()> {
            let db = Arc::clone(&self.index);
            tokio::task::spawn_blocking(move || {
                let guard = db.lock().unwrap_or_else(PoisonError::into_inner);
                guard.latest_started_at(&camera).map_err(|_| ())
            })
            .await
            .map_err(|_| ())?
        }
    }
}

#[tokio::test]
async fn the_child_module_shape_bypasses_the_permits_and_compiles() {
    let dir = tempfile::tempdir().unwrap();
    let shared = SharedIndex::new(open_index(dir.path()));
    let held: Vec<_> = (0..LOOKUP_PERMITS)
        .map(|_| {
            Arc::clone(&shared.lookups.permits)
                .try_acquire_owned()
                .unwrap()
        })
        .collect();
    assert_eq!(shared.lookups.permits.available_permits(), 0);
    // No permit is free, yet the bare path answers at once: it is outside the bound.
    let got = tokio::time::timeout(HANG, shared.latest_for(camera())).await;
    assert!(matches!(got, Ok(Ok(None))));
    drop(held);
}
