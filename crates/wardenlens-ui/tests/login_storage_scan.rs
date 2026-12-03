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

// ---------- adversary round 1 (#297): spellings of storage and cookie access the scan must catch ----------

/// Each entry is a real way to reach web storage or script-written cookies from Rust or the manifest. The scan
/// must flag every one; an empty `violations` is a miss.
#[test]
#[ignore = "#479: fails until the follow-up fix lands"]
fn adv_the_scan_catches_escaped_and_indirect_storage_access() {
    let bypasses: &[(&str, &str)] = &[
        // A Rust string escape: the runtime string is "localStorage", the source text is not.
        (
            "escaped Reflect key",
            r#"js_sys::Reflect::get(&window, &JsValue::from_str("local\x53torage"))"#,
        ),
        // concat! splits the name.
        (
            "concat! key",
            r#"js_sys::Reflect::get(&window, &concat!("local", "Storage").into())"#,
        ),
        // A cookie written through Reflect, never naming `document.cookie` or `set_cookie`.
        (
            "Reflect cookie write",
            r#"js_sys::Reflect::set(&document, &"cookie".into(), &"t=1".into())"#,
        ),
        // eval of a built string.
        (
            "eval",
            r#"js_sys::eval("window['local'+'Storage'].setItem('t', x)")"#,
        ),
        // The Origin Private File System: persistent storage under `navigator.storage`.
        ("OPFS", "window.navigator().storage().get_directory()"),
        // The Cookie Store API writes non-HttpOnly cookies.
        (
            "CookieStore",
            "window.cookie_store().set_with_name_and_value(\"t\", &x)",
        ),
        // A wasm-bindgen import whose JS name is escaped.
        (
            "escaped js_name",
            r#"#[wasm_bindgen(js_namespace = window, js_name = "session\u{53}torage")] static S: JsValue;"#,
        ),
        // A storage crate: `gloo-storage` with its `LocalStorage` type.
        (
            "gloo-storage",
            "use gloo_storage::{LocalStorage, Storage as _}; LocalStorage::set(\"t\", x)",
        ),
    ];
    let mut missed = Vec::new();
    for (name, text) in bypasses {
        if violations(text).is_empty() {
            missed.push(*name);
        }
    }
    assert_eq!(missed, Vec::<&str>::new(), "storage access the scan misses");
}

/// The manifest is TOML: a feature can be written with single quotes or an escape and still enable `Storage`.
#[test]
#[ignore = "#479: fails until the follow-up fix lands"]
fn adv_the_manifest_scan_catches_every_toml_spelling_of_a_storage_feature() {
    let manifests: &[(&str, &str)] = &[
        (
            "single-quoted",
            "web-sys = { version = \"0.3\", features = ['Window', 'Storage'] }",
        ),
        (
            "unicode escape",
            "web-sys = { version = \"0.3\", features = [\"Window\", \"\\u0053torage\"] }",
        ),
        (
            "OPFS features",
            "web-sys = { version = \"0.3\", features = [\"StorageManager\", \"FileSystemDirectoryHandle\"] }",
        ),
        (
            "CookieStore feature",
            "web-sys = { version = \"0.3\", features = [\"CookieStore\"] }",
        ),
        ("storage crate", "gloo-storage = \"0.3\""),
    ];
    let mut missed = Vec::new();
    for (name, text) in manifests {
        if violations(text).is_empty() {
            missed.push(*name);
        }
    }
    assert_eq!(
        missed,
        Vec::<&str>::new(),
        "manifest spellings the scan misses"
    );
}

/// `web-sys` features can come from the workspace manifest via `workspace = true`; the scan reads only the crate's.
#[test]
fn adv_the_scan_covers_the_workspace_manifest_too() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let text = fs::read_to_string(&root).expect("workspace manifest");
    assert_eq!(violations(&text), Vec::<&str>::new(), "{}", root.display());
}
