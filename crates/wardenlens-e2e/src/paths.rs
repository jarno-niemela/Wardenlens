//! Where the harness reads and writes (ADR 0011 section 1): everything is anchored to the workspace root,
//! never to the working directory `cargo test` happens to run in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The workspace root: two levels above this crate's manifest directory.
#[must_use]
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `<target>`: `CARGO_TARGET_DIR` when set, `<workspace root>/target` otherwise. A relative value is
/// resolved against the workspace root.
#[must_use]
pub fn target_dir(env: &BTreeMap<String, String>) -> PathBuf {
    resolve(env, "CARGO_TARGET_DIR", "target")
}

/// The built UI bundle: `$WARDENLENS_UI_DIST` when set (a relative value is resolved against the
/// workspace root), else `<workspace root>/target/ui/dist` whatever `CARGO_TARGET_DIR` says, because that
/// is where `scripts/ui-build` writes.
#[must_use]
pub fn ui_dist(env: &BTreeMap<String, String>) -> PathBuf {
    resolve(env, "WARDENLENS_UI_DIST", "target/ui/dist")
}

/// The directory the diff images go to: `<target>/e2e`.
#[must_use]
pub fn diff_dir(env: &BTreeMap<String, String>) -> PathBuf {
    target_dir(env).join("e2e")
}

fn resolve(env: &BTreeMap<String, String>, var: &str, default: &str) -> PathBuf {
    let root = workspace_root();
    match env.get(var) {
        Some(v) => root.join(v),
        None => root.join(default),
    }
}

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
