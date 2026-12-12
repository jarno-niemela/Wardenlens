//! Where the harness reads and writes (ADR 0011 section 1): everything is anchored to the workspace root,
//! never to the working directory `cargo test` happens to run in.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::error::Error;

/// The workspace root: two levels above this crate's manifest directory.
#[must_use]
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `<target>`: `CARGO_TARGET_DIR` when set, `<workspace root>/target` otherwise. A relative value is
/// resolved against the workspace root.
#[must_use]
pub fn target_dir(env: &BTreeMap<String, String>) -> PathBuf {
    resolve(&workspace_root(), env, "CARGO_TARGET_DIR", "target")
}

/// The built UI bundle: `$WARDENLENS_UI_DIST` when set (a relative value is resolved against the
/// workspace root), else `<workspace root>/target/ui/dist` whatever `CARGO_TARGET_DIR` says, because that
/// is where `scripts/ui-build` writes.
///
/// Inside `scripts/gate-ui` (the marker `WARDENLENS_E2E_GATE` is present, with any value) the only accepted
/// path is `<workspace root>/target/ui/dist`, the one that script builds and exports: a cargo `[env]` entry
/// with `force = true` could otherwise point the run at a stale bundle (ADR 0011 section 9, #638).
///
/// # Errors
///
/// [`Error::UiDistInGate`] when the marker is present and the path is any other directory than the built bundle.
pub fn ui_dist(env: &BTreeMap<String, String>) -> Result<PathBuf, Error> {
    ui_dist_under(&workspace_root(), env)
}

/// [`ui_dist`] with the workspace root given (the tests use a temporary one).
fn ui_dist_under(root: &Path, env: &BTreeMap<String, String>) -> Result<PathBuf, Error> {
    let path = resolve(root, env, "WARDENLENS_UI_DIST", "target/ui/dist");
    if env.contains_key(crate::baseline::GATE_MARKER) {
        let expected = root.join("target/ui/dist");
        if !same_directory(&path, &expected) {
            return Err(Error::UiDistInGate {
                variable: crate::baseline::GATE_MARKER,
                path,
                expected,
            });
        }
        // The accepted path IS the expected one, never the caller's spelling of it: whatever that spelling
        // opens, the run reads the bundle gate-ui built.
        return Ok(expected);
    }
    Ok(path)
}

/// Whether two paths name the same place: equal after dropping `.` and resolving `..` by text (only where no
/// component a `..` pops is a symlink, because the kernel resolves that `..` AFTER following the link), or both
/// resolvable and equal after the filesystem resolves links.
fn same_directory(a: &Path, b: &Path) -> bool {
    if lexical_checked(a).is_some_and(|l| l == lexical(b)) {
        return true;
    }
    matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// `p` with `.` dropped and `..` resolved by text.
fn lexical(p: &Path) -> PathBuf {
    resolve_dots(p, false).unwrap_or_default()
}

/// [`lexical`], or `None` when a component a `..` pops is a symlink (the text then names another place than the kernel
/// opens). Every popped component is checked, not only the one before the first `..`.
fn lexical_checked(p: &Path) -> Option<PathBuf> {
    resolve_dots(p, true)
}

/// [`lexical`]; with `check_links`, `None` at the first popped component that is a symlink. It is checked on the path
/// built so far, which equals the real path as long as every earlier pop passed.
fn resolve_dots(p: &Path, check_links: bool) -> Option<PathBuf> {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    if check_links
                        && std::fs::symlink_metadata(parts.iter().collect::<PathBuf>())
                            .is_ok_and(|m| m.file_type().is_symlink())
                    {
                        return None;
                    }
                    parts.pop();
                }
                // `/..` is `/`.
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => parts.push(c),
            },
            other => parts.push(other),
        }
    }
    Some(parts.iter().collect())
}

/// The directory the diff images go to: `<target>/e2e`.
#[must_use]
pub fn diff_dir(env: &BTreeMap<String, String>) -> PathBuf {
    target_dir(env).join("e2e")
}

fn resolve(root: &Path, env: &BTreeMap<String, String>, var: &str, default: &str) -> PathBuf {
    match env.get(var) {
        Some(v) => root.join(v),
        None => root.join(default),
    }
}

#[cfg(test)]
#[path = "paths_tests.rs"]
mod tests;
