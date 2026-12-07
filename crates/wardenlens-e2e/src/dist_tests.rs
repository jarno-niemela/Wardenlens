//! Unit tests of the real-bundle loader: a good directory loads; every way a directory can be wrong is a
//! named error that says how to build the bundle.

use std::path::Path;

use serde_json::json;

use super::*;
use crate::bundle::{asset_name, hex};

fn sha(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    hex(&Sha256::digest(bytes))
}

/// A directory with an index and one script; `claimed` is the size the manifest states for the script.
fn write_dist(dir: &Path, script: &[u8], claimed: usize) {
    let index = b"<!doctype html><title>t</title>";
    let name = asset_name("app", "js", script);
    let manifest = json!({
        "schema": 1,
        "index": "index.html",
        "openapi_sha256": sha(b"x"),
        "files": [
            { "name": "index.html", "size": index.len(), "sha256": sha(index) },
            { "name": name, "size": claimed, "sha256": sha(script) },
        ],
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    std::fs::write(dir.join("index.html"), index).unwrap();
    std::fs::write(dir.join(&name), script).unwrap();
}

#[test]
fn a_good_directory_loads() {
    let dir = tempfile::tempdir().unwrap();
    write_dist(dir.path(), b"1;", 2);
    assert_eq!(load_ui_dist(dir.path()).unwrap().bundle_id().len(), 16);
}

#[test]
fn every_bad_directory_is_a_named_error_with_the_build_command() {
    let dir = tempfile::tempdir().unwrap();
    let nothing = dir.path().join("nothing");
    let cases: Vec<(&str, Error)> =
        vec![("missing directory", load_ui_dist(&nothing).unwrap_err())];
    for (what, e) in cases {
        let m = e.to_string();
        assert!(
            m.contains("scripts/ui-build") && m.contains("cannot open manifest.json"),
            "{what}: {m}"
        );
    }

    // A file longer than the manifest says, and one shorter.
    for (script, claimed) in [(&b"12345"[..], 2_usize), (&b"1;"[..], 5)] {
        let d = tempfile::tempdir().unwrap();
        write_dist(d.path(), script, claimed);
        let m = load_ui_dist(d.path()).unwrap_err().to_string();
        let want = format!("is not the {claimed} bytes the manifest names");
        assert!(m.contains(&want) && m.contains("app-"), "{m}");
    }

    // A file whose bytes changed (same size): the router's own hash check refuses it.
    let d = tempfile::tempdir().unwrap();
    write_dist(d.path(), b"1;", 2);
    let name = asset_name("app", "js", b"1;");
    std::fs::write(d.path().join(&name), b"2;").unwrap();
    let m = load_ui_dist(d.path()).unwrap_err().to_string();
    assert!(m.contains("scripts/ui-build") && m.contains("app-"), "{m}");

    // A file the manifest names that is not there.
    let d = tempfile::tempdir().unwrap();
    write_dist(d.path(), b"1;", 2);
    std::fs::remove_file(d.path().join(&name)).unwrap();
    let m = load_ui_dist(d.path()).unwrap_err().to_string();
    assert!(m.contains("cannot open"), "{m}");

    // A manifest that is not JSON.
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("manifest.json"), b"{").unwrap();
    let m = load_ui_dist(d.path()).unwrap_err().to_string();
    assert!(
        m.contains("manifest.json:") && m.contains("scripts/ui-build"),
        "{m}"
    );
}

#[test]
fn an_oversized_manifest_is_refused_without_being_read_whole() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("manifest.json"),
        vec![b' '; MAX_MANIFEST_BYTES + 10],
    )
    .unwrap();
    let m = load_ui_dist(d.path()).unwrap_err().to_string();
    assert!(
        m.contains("manifest.json:") && m.contains("scripts/ui-build"),
        "{m}"
    );
}
