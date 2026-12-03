//! Source scans over the crate directory (ADR 0010 sections 3 and 7).
//!
//! * R1 guard: the text `/api/` or `/api/v1` appears in no file of the crate other than `src/api/ops.rs`. This
//!   catches accidents, not deliberate evasion (a path assembled from pieces passes it); the contract test and
//!   review are the other layers.
//! * No hand-written JavaScript is part of the crate (ruling R8), and no `inline_js` or `module =` binding.
//! * The crate declares no Cargo features.

#![expect(
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::string_slice,
    reason = "test helper code: a failing helper must fail the test loudly; the scan does bounded offset arithmetic"
)]

use std::fs;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readable directory") {
        let path = entry.expect("entry").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        if path.is_dir() {
            if name != "target" && name != "tests" {
                walk(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

fn crate_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    walk(Path::new(env!("CARGO_MANIFEST_DIR")), &mut files);
    files
}

fn rel(path: &Path) -> String {
    path.strip_prefix(env!("CARGO_MANIFEST_DIR"))
        .expect("under the crate")
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
fn the_walk_finds_the_known_files() {
    let names: Vec<String> = crate_files().iter().map(|p| rel(p)).collect();
    for known in [
        "src/lib.rs",
        "src/api/ops.rs",
        "src/routes.rs",
        "index.template.html",
        "style/app.css",
    ] {
        assert!(
            names.iter().any(|n| n == known),
            "the walk did not find {known}: {names:?}"
        );
    }
}

#[test]
fn api_paths_appear_only_in_the_operation_table() {
    let mut scanned = 0;
    for path in crate_files() {
        let name = rel(&path);
        if !["rs", "html", "css", "js"].contains(
            &path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default(),
        ) {
            continue;
        }
        scanned += 1;
        let text = fs::read_to_string(&path).expect("UTF-8 source");
        let has = text.contains("\"/api/") || text.contains("/api/v1");
        if name == "src/api/ops.rs" {
            assert!(has, "the operation table lost its paths");
        } else {
            assert!(
                !has,
                "{name} mentions an API path; only src/api/ops.rs may (R1)"
            );
        }
    }
    assert!(scanned >= 5, "the scan looked at only {scanned} files");
}

#[test]
fn no_handwritten_javascript() {
    for path in crate_files() {
        let name = rel(&path);
        assert!(
            path.extension().and_then(|e| e.to_str()) != Some("js"),
            "{name} is JavaScript"
        );
        if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let text = fs::read_to_string(&path).expect("UTF-8 source");
            assert!(!text.contains("inline_js"), "{name} uses inline_js");
            assert!(
                !text.contains("wasm_bindgen(module"),
                "{name} uses a JS module binding"
            );
        }
    }
}

#[test]
fn the_crate_declares_no_cargo_features_and_no_workspace_dependency() {
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("manifest");
    assert!(!manifest.contains("[features]"));
    assert!(!manifest.contains("wardenlens-core"));
    assert!(!manifest.contains("wardenlens-api"));
    assert!(!manifest.contains("wardenlens-cli"));
}

// ---- reactive reads after an await (task #303) ----
//
// In reactive_graph 0.2 the plain reads of a signal or stored value (`get`, `get_untracked`, `with`, `with_untracked`,
// `update_untracked`, and the `StoredValue` forms) PANIC when the owner was disposed, which happens when the user
// leaves the page while a request is in flight. The `try_*` forms return `None` instead. So after the first `.await` of
// an async block no plain read may appear. This is a line-and-brace heuristic over the source text (it does not parse
// Rust: a string or comment containing braces can confuse it, and a read hidden in a helper function called after the
// await is not seen); the helper functions of the UI take signals and use `try_*` themselves, and review is the other
// layer.

const PLAIN_READS: &[&str] = &[
    ".get()",
    ".get_untracked()",
    ".with(",
    ".with_untracked(",
    ".update(",
    ".update_untracked(",
    ".get_value()",
    ".with_value(",
    ".update_value(",
];

/// The plain reads that follow the first `.await` inside an `async` block of `text`.
fn plain_reads_after_await(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("async") {
        let start = from + at;
        from = start + "async".len();
        let rest = &text[from..];
        let trimmed = rest.trim_start();
        let trimmed = trimmed
            .strip_prefix("move")
            .map_or(trimmed, str::trim_start);
        if !trimmed.starts_with('{') {
            continue;
        }
        let open = text.len() - trimmed.len();
        let mut depth = 0usize;
        let mut close = text.len();
        for (i, ch) in text[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = open + i;
                        break;
                    }
                }
                _ => {}
            }
        }
        let body = &text[open..close];
        let Some(await_at) = body.find(".await") else {
            continue;
        };
        let after = &body[await_at..];
        for token in PLAIN_READS {
            if after.contains(token) {
                found.push(format!("`{token}` after an `.await`"));
            }
        }
    }
    found
}

#[test]
fn no_plain_reactive_read_follows_an_await_in_the_sources() {
    let mut scanned = 0;
    for path in crate_files() {
        if path.extension().and_then(|e| e.to_str()) != Some("rs")
            || !rel(&path).starts_with("src/")
        {
            continue;
        }
        scanned += 1;
        let text = fs::read_to_string(&path).expect("UTF-8 source");
        let found = plain_reads_after_await(&text);
        assert!(found.is_empty(), "{}: {found:?}", rel(&path));
    }
    assert!(scanned >= 8, "the scan looked at only {scanned} files");
}

#[test]
fn the_await_scan_flags_each_plain_read_and_passes_the_try_forms() {
    for token in PLAIN_READS {
        let bad = format!("spawn_local(async move {{ let r = f().await; x{token}; }});");
        assert_eq!(plain_reads_after_await(&bad).len(), 1, "{token}");
    }
    // The same reads before the await, and the try_ forms after it, are fine.
    let before = "spawn_local(async move { let n = s.get_untracked(); f().await; s.set(n); });";
    assert_eq!(plain_reads_after_await(before).len(), 0);
    let good = "spawn_local(async { f().await; s.try_get_untracked(); s.try_update(|v| *v = 1); \
                v.try_with_value(|x| *x); s.set(1); });";
    assert!(
        plain_reads_after_await(good).is_empty(),
        "{:?}",
        plain_reads_after_await(good)
    );
    // A nested block and a plain `async {` are both seen; a block with no await is not.
    let nested = "async { if a { g().await; } else { s.get() } }";
    assert_eq!(plain_reads_after_await(nested).len(), 1);
    assert_eq!(plain_reads_after_await("async { s.get() }").len(), 0);
    // The `Client::get` method is not a signal read.
    assert_eq!(
        plain_reads_after_await("async { f().await; c.get::<T>(&OP, &[], &[]) }").len(),
        0
    );
}
