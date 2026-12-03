//! #297 security rule: no token or password is ever written to web storage, and script never touches cookies
//! (the session lives only in the `HttpOnly` cookie, which script cannot read anyway).
//!
//! A source scan over `src/` and the manifest: no storage API name, no `web-sys` `Storage` feature, no cookie
//! access. `violations` is tested against fabricated bad inputs so the scan itself cannot silently pass.

#![expect(
    clippy::expect_used,
    reason = "test helper code: a failing helper must fail the test loudly"
)]

use std::fs;
use std::path::{Path, PathBuf};

/// Substrings that mean web storage, cookie or `IndexedDB` access, in Rust sources and the manifest.
const FORBIDDEN: &[&str] = &[
    "localStorage",
    "sessionStorage",
    "local_storage",
    "session_storage",
    "indexedDB",
    "indexed_db",
    "IdbFactory",
    "\"Storage\"",
    "\"StorageEvent\"",
    "document.cookie",
    "set_cookie",
    "HtmlDocument",
    "\"CacheStorage\"",
    "\"Cache\"",
];

fn violations(text: &str) -> Vec<&'static str> {
    FORBIDDEN
        .iter()
        .copied()
        .filter(|needle| text.contains(needle))
        .collect()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readable directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_scan_catches_every_forbidden_spelling() {
    for needle in FORBIDDEN {
        assert_eq!(violations(&format!("x {needle} y")), [*needle], "{needle}");
    }
    assert_eq!(
        violations("let csrf = state.csrf_token();"),
        Vec::<&str>::new()
    );
}

#[test]
fn the_scan_reads_the_real_sources() {
    let mut files = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let names: Vec<String> = files
        .iter()
        .filter_map(|f| f.file_name().and_then(|n| n.to_str()).map(str::to_owned))
        .collect();
    for known in ["session.rs", "client.rs", "web.rs", "app.rs"] {
        assert!(names.iter().any(|n| n == known), "{known} not scanned");
    }
}

#[test]
fn no_source_touches_web_storage_or_cookies() {
    let mut files = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    files.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"));
    for file in files {
        let text = fs::read_to_string(&file).expect("UTF-8 file");
        assert_eq!(violations(&text), Vec::<&str>::new(), "{}", file.display());
    }
}
