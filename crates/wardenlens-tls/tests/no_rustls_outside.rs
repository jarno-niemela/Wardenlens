//! Source scan (ADR 0016 Decision 3, layer 2): no file anywhere under `crates/` except `crates/wardenlens-tls`
//! names `rustls` or `tokio_rustls`. `tokio-rustls` re-exports rustls types, so a dependent can name them without a
//! `rustls` dependency edge: the cargo-deny bans (layer 1) cannot see that, this scan can.
//!
//! Every file counts, whatever its extension (a `#[path]` module or an `include!` can name any file), not only `src/`, `tests/`, `benches/`, `examples/` and `build.rs`, so a `#[path]` module or
//! an `include!` of a stray file is covered too. **Comments count**: a scan cannot tell a comment from a string literal
//! reliably, so no mention is exempt (other crates say "the TLS crate"). The match is case-insensitive and on the
//! substring `rustls`, which contains `tokio_rustls` and `tokio-rustls`. Symlinks are not followed and are reported.
#![expect(clippy::unwrap_used, reason = "test code")]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The substring a source file must not contain (lower case; the file text is lower-cased first).
const FORBIDDEN: [&str; 2] = ["rustls", "tokio_rustls"];

#[derive(Debug, Default)]
struct Scan {
    scanned: Vec<PathBuf>,
    violations: Vec<String>,
}

/// Walk `dir`, skipping exactly the directory `skip`, and record every file and every violation.
fn walk(dir: &Path, skip: &Path, scan: &mut Scan) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            scan.violations.push(format!(
                "{}: a symlink under crates/ is not followed; remove it",
                path.display()
            ));
        } else if kind.is_dir() {
            if path != skip {
                walk(&path, skip, scan)?;
            }
        } else {
            // Lossy: a file that is not UTF-8 is still scanned, and a replacement character cannot hide a token.
            let text = String::from_utf8_lossy(&fs::read(&path)?).to_lowercase();
            scan.scanned.push(path.clone());
            // One violation per file: `tokio_rustls` contains `rustls`, so a file would otherwise be reported twice.
            if let Some(token) = FORBIDDEN.iter().find(|t| text.contains(**t)) {
                scan.violations
                    .push(format!("{}: names `{token}`", path.display()));
            }
        }
    }
    Ok(())
}

fn scan_crates(crates_dir: &Path) -> io::Result<Scan> {
    let mut scan = Scan::default();
    walk(crates_dir, &crates_dir.join("wardenlens-tls"), &mut scan)?;
    Ok(scan)
}

#[test]
fn no_crate_but_wardenlens_tls_names_rustls() {
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(crates_dir.ends_with("crates"), "{}", crates_dir.display());
    let scan = scan_crates(&crates_dir).unwrap();
    assert!(
        scan.violations.is_empty(),
        "other crates must not name the TLS stack:\n{}",
        scan.violations.join("\n")
    );
    // The scan reached the other crates (a walk of the wrong directory would pass vacuously) and skipped our own.
    assert!(
        scan.scanned
            .contains(&crates_dir.join("wardenlens-core/src/lib.rs")),
        "{:?}",
        scan.scanned.len()
    );
    assert!(
        scan.scanned
            .contains(&crates_dir.join("wardenlens-cli/src/main.rs"))
    );
    assert!(
        scan.scanned
            .iter()
            .all(|p| !p.starts_with(crates_dir.join("wardenlens-tls")))
    );
}

// ---- the self-test: a seeded temporary tree, one failure expected per token and per place ----

fn put(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn clean_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let crates = dir.path().join("crates");
    put(&crates, "wardenlens-core/src/lib.rs", "pub fn f() {}\n");
    put(&crates, "wardenlens-cli/src/main.rs", "fn main() {}\n");
    dir
}

#[test]
fn a_clean_tree_passes() {
    let dir = clean_tree();
    let scan = scan_crates(&dir.path().join("crates")).unwrap();
    assert!(scan.violations.is_empty(), "{:?}", scan.violations);
    assert_eq!(scan.scanned.len(), 2);
}

#[test]
fn each_token_fails_in_code_in_a_comment_in_tests_in_a_nested_module_and_in_a_stray_file() {
    // (place, relative path, how the token is written). The stray file is outside src, tests, benches and examples.
    let places: [(&str, &str, &str); 7] = [
        (
            "code",
            "wardenlens-cli/src/main.rs",
            "use TOKEN::ServerConfig;\nfn main() {}\n",
        ),
        (
            "comment",
            "wardenlens-cli/src/main.rs",
            "// built on TOKEN\nfn main() {}\n",
        ),
        (
            "block comment",
            "wardenlens-cli/src/main.rs",
            "/* TOKEN */\nfn main() {}\n",
        ),
        (
            "tests file",
            "wardenlens-core/tests/t.rs",
            "use TOKEN::ServerConfig;\n",
        ),
        (
            "nested module",
            "wardenlens-core/src/a/b/c/deep.rs",
            "use TOKEN::ServerConfig;\n",
        ),
        (
            "stray file",
            "wardenlens-core/stray/dir/x.rs",
            "include!(\"TOKEN\");\n",
        ),
        (
            "build script",
            "wardenlens-core/build.rs",
            "use TOKEN::ServerConfig;\n",
        ),
    ];
    for token in FORBIDDEN {
        for (place, rel, template) in places {
            let dir = clean_tree();
            let crates = dir.path().join("crates");
            put(&crates, rel, &template.replace("TOKEN", token));
            let scan = scan_crates(&crates).unwrap();
            assert_eq!(
                scan.violations.len(),
                1,
                "{token} in {place}: {:?}",
                scan.violations
            );
            assert!(
                scan.violations[0].contains(rel),
                "{token} in {place}: {:?}",
                scan.violations
            );
        }
    }
}

#[test]
fn the_match_is_case_insensitive_and_covers_the_hyphenated_crate_name() {
    for text in [
        "// Rustls\n",
        "// RUSTLS\n",
        "// tokio-rustls\n",
        "// Tokio_Rustls\n",
    ] {
        let dir = clean_tree();
        let crates = dir.path().join("crates");
        put(&crates, "wardenlens-core/src/x.rs", text);
        assert_eq!(scan_crates(&crates).unwrap().violations.len(), 1, "{text}");
    }
}

#[test]
fn the_tls_crate_itself_is_exempt_but_a_same_named_directory_elsewhere_is_not() {
    let dir = clean_tree();
    let crates = dir.path().join("crates");
    put(
        &crates,
        "wardenlens-tls/src/lib.rs",
        "use rustls::ServerConfig;\n",
    );
    put(
        &crates,
        "wardenlens-tls/tests/t.rs",
        "use tokio_rustls::TlsAcceptor;\n",
    );
    let scan = scan_crates(&crates).unwrap();
    assert!(scan.violations.is_empty(), "{:?}", scan.violations);
    put(
        &crates,
        "wardenlens-core/src/wardenlens-tls/lib.rs",
        "use rustls::ServerConfig;\n",
    );
    assert_eq!(scan_crates(&crates).unwrap().violations.len(), 1);
}

#[test]
fn every_file_is_scanned_whatever_its_extension() {
    // A `#[path]` module or an `include!` can name any file, so a source of another extension is a source too
    // (round 2 of PR #510). A manifest or a readme that names the stack is refused as well: other crates say "the TLS
    // crate", and a dependency would be caught by the bans anyway.
    for rel in [
        "wardenlens-core/README.md",
        "wardenlens-core/Cargo.toml",
        "wardenlens-core/src/x.inc",
        "wardenlens-core/noext",
    ] {
        let dir = clean_tree();
        let crates = dir.path().join("crates");
        put(&crates, rel, "# rustls\n");
        assert_eq!(scan_crates(&crates).unwrap().violations.len(), 1, "{rel}");
    }
}

#[test]
fn a_symlink_is_reported_not_followed() {
    let dir = clean_tree();
    let crates = dir.path().join("crates");
    std::os::unix::fs::symlink("/nonexistent", crates.join("wardenlens-core/src/link.rs")).unwrap();
    let scan = scan_crates(&crates).unwrap();
    assert_eq!(scan.violations.len(), 1, "{:?}", scan.violations);
    assert!(scan.violations[0].contains("link.rs") && scan.violations[0].contains("symlink"));
}

#[test]
fn a_file_that_is_not_utf8_is_still_scanned() {
    let dir = clean_tree();
    let crates = dir.path().join("crates");
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend_from_slice(b"// rustls\n");
    fs::write(crates.join("wardenlens-core/src/bin.rs"), bytes).unwrap();
    assert_eq!(scan_crates(&crates).unwrap().violations.len(), 1);
}

// ---- adversary (PR #510 r1): a module or include whose file is not `*.rs` ----

#[test]
fn adversary_a_path_module_or_include_with_another_extension_is_caught() {
    for (rel, include) in [
        (
            "wardenlens-core/src/tls.inc",
            "#[path = \"tls.inc\"]\nmod tls;\n",
        ),
        ("wardenlens-core/src/gen.in", "include!(\"gen.in\");\n"),
    ] {
        let dir = clean_tree();
        let crates = dir.path().join("crates");
        put(&crates, "wardenlens-core/src/lib.rs", include);
        put(
            &crates,
            rel,
            "pub use tokio_rustls::rustls::ServerConfig;\n",
        );
        let scan = scan_crates(&crates).unwrap();
        assert_eq!(scan.violations.len(), 1, "{rel}: {:?}", scan.violations);
    }
}
