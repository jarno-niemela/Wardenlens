//! Unit tests of `bundle`.

use serde_json::json;

use super::*;

#[test]
fn hex_is_lower_case_two_digits_per_byte() {
    assert_eq!(hex(&[]), "");
    assert_eq!(hex(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
    // The well-known digest of the empty input: an independent check of the hash wiring.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn an_asset_name_is_the_stem_the_first_16_digits_of_the_hash_and_js() {
    let name = asset_name("probe", "js", b"");
    assert_eq!(name, "probe-e3b0c44298fc1c14.js");
    assert_ne!(
        asset_name("probe", "js", b"a"),
        asset_name("probe", "js", b"b")
    );
    assert_ne!(
        asset_name("probe", "js", b"a"),
        asset_name("probe", "css", b"a")
    );
}

#[test]
fn the_index_receives_the_script_paths_in_order() {
    let mut seen = Vec::new();
    let bundle = synthetic_bundle(
        |paths| {
            seen = paths.to_vec();
            "<!doctype html><title>t</title>".to_owned()
        },
        &[("one", "js", b"1;"), ("two", "js", b"2;")],
    )
    .unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0],
        format!("/assets/{}", asset_name("one", "js", b"1;"))
    );
    assert_eq!(
        seen[1],
        format!("/assets/{}", asset_name("two", "js", b"2;"))
    );
    assert_eq!(bundle.bundle_id().len(), 16);
}

#[test]
fn a_bundle_with_no_script_is_valid() {
    assert!(synthetic_bundle(|p| format!("<p>{}</p>", p.len()), &[]).is_ok());
}

#[test]
fn a_stem_the_router_refuses_is_a_named_router_error() {
    for stem in ["Upper", "has-dash", "has.dot", "", "sp ace", "a/b"] {
        let err = synthetic_bundle(|_| "x".to_owned(), &[(stem, "js", b"1;")]).unwrap_err();
        assert!(
            matches!(&err, Error::Router(m) if m.contains("synthetic UI bundle")),
            "{stem:?}: {err}"
        );
    }
}

#[test]
fn two_scripts_with_the_same_stem_and_source_are_refused() {
    let err = synthetic_bundle(
        |_| "x".to_owned(),
        &[("a", "js", b"1;"), ("a", "js", b"1;")],
    )
    .unwrap_err();
    assert!(matches!(err, Error::Router(_)), "{err}");
}

#[test]
fn every_extension_of_the_probe_is_accepted_and_one_the_router_does_not_know_is_refused() {
    let wasm = b"\0asm\x01\0\0\0";
    for ext in ["js", "css", "wasm", "svg", "png"] {
        assert!(
            synthetic_bundle(|_| "x".to_owned(), &[("f", ext, wasm)]).is_ok(),
            "{ext}"
        );
    }
    for ext in ["exe", "html", ""] {
        assert!(
            synthetic_bundle(|_| "x".to_owned(), &[("f", ext, wasm)]).is_err(),
            "{ext:?}"
        );
    }
}

// ---- real_bundle: the built bundle on disk ----------------------------------------------------------------------

/// A dist directory as `scripts/ui-build` writes it: `manifest.json`, `index.html`, one script with a gzip variant.
fn write_dist(dir: &std::path::Path) -> String {
    let script = b"console.log(1);";
    let name = asset_name("probe", "js", script);
    let gz = b"not really gzip, the loader checks sizes and hashes";
    let index = b"<!doctype html><title>t</title>";
    let manifest = json!({
        "schema": 1,
        "index": "index.html",
        "openapi_sha256": sha256_hex(b"x"),
        "files": [
            { "name": "index.html", "size": index.len(), "sha256": sha256_hex(index) },
            {
                "name": name,
                "size": script.len(),
                "sha256": sha256_hex(script),
                "gzip": { "size": gz.len(), "sha256": sha256_hex(gz) },
            },
        ],
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    std::fs::write(dir.join("index.html"), index).unwrap();
    std::fs::write(dir.join(&name), script).unwrap();
    std::fs::write(dir.join(format!("{name}.gz")), gz).unwrap();
    name
}

#[test]
fn the_built_bundle_is_read_from_disk_with_its_gzip_variants() {
    let dir = tempfile::tempdir().unwrap();
    write_dist(dir.path());
    let bundle = real_bundle(dir.path()).unwrap();
    assert_eq!(bundle.bundle_id().len(), 16);
}

#[test]
fn a_missing_manifest_names_the_file_and_the_command_that_builds_it() {
    let dir = tempfile::tempdir().unwrap();
    let err = real_bundle(dir.path()).unwrap_err().to_string();
    assert!(err.contains("manifest.json"), "{err}");
    assert!(err.contains("scripts/ui-build"), "{err}");
}

#[test]
fn a_file_the_manifest_names_but_the_directory_lacks_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let name = write_dist(dir.path());
    std::fs::remove_file(dir.path().join(&name)).unwrap();
    let err = real_bundle(dir.path()).unwrap_err().to_string();
    assert!(err.contains(&name), "{err}");
    // And its gzip variant.
    let dir = tempfile::tempdir().unwrap();
    let name = write_dist(dir.path());
    std::fs::remove_file(dir.path().join(format!("{name}.gz"))).unwrap();
    let err = real_bundle(dir.path()).unwrap_err().to_string();
    assert!(err.contains(&format!("{name}.gz")), "{err}");
}

#[test]
fn a_file_that_is_not_what_the_manifest_hashed_is_refused_by_the_loader() {
    let dir = tempfile::tempdir().unwrap();
    let name = write_dist(dir.path());
    // Same length, other bytes: the size passes, the hash does not.
    std::fs::write(dir.path().join(&name), b"console.log(2);").unwrap();
    assert!(real_bundle(dir.path()).is_err());
}

#[test]
fn a_manifest_that_is_not_a_manifest_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("manifest.json"), b"{}").unwrap();
    assert!(real_bundle(dir.path()).is_err());
}
