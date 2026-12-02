//! Source scans over the crate directory (ADR 0010 sections 3 and 7).
//!
//! * R1 guard: the text `/api/` or `/api/v1` appears in no file of the crate other than `src/api/ops.rs`. This
//!   catches accidents, not deliberate evasion (a path assembled from pieces passes it); the contract test and
//!   review are the other layers.
//! * No hand-written JavaScript is part of the crate (ruling R8), and no `inline_js` or `module =` binding.
//! * The crate declares no Cargo features.

#![expect(
    clippy::expect_used,
    reason = "test helper code: a failing helper must fail the test loudly"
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
