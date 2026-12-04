//! Unit tests of `bundle`.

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
