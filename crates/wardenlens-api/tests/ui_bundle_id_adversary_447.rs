//! #447 adversary: `UiAssets::bundle_id` (ADR 0010 section 9) against an oracle written from the
//! ADR text and against `scripts/ui-build`'s spelling: the first 16 hex digits of the SHA-256 of
//! `<name> <sha256>\n` for every manifest file except `index.html`, in manifest order. It must not
//! depend on the index, on gzip variants, on the order the files are supplied in, or on manifest
//! fields other than name and digest.
#![expect(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]

use axum::body::Bytes;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use wardenlens_api::{UiAssets, UiFile};

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in Sha256::digest(data) {
        write!(out, "{b:02x}").ok();
    }
    out
}

struct Part {
    name: String,
    raw: &'static [u8],
    gzip: Option<&'static [u8]>,
}

fn part(stem: &str, ext: &str, raw: &'static [u8], gzip: Option<&'static [u8]>) -> Part {
    Part {
        name: format!("{stem}-{}.{ext}", &hex(raw)[..16]),
        raw,
        gzip,
    }
}

/// Builds the bundle from `index` and `parts` in that manifest order, with the files supplied in
/// `supply` order (indexes into `parts`).
fn build(
    index: &'static [u8],
    index_gz: Option<&'static [u8]>,
    parts: &[Part],
    supply: &[usize],
) -> UiAssets {
    let mut entries: Vec<Value> = Vec::new();
    let mut ie = json!({"name": "index.html", "size": index.len(), "sha256": hex(index)});
    if let Some(g) = index_gz {
        ie["gzip"] = json!({"size": g.len(), "sha256": hex(g)});
    }
    entries.push(ie);
    for p in parts {
        let mut e = json!({"name": p.name, "size": p.raw.len(), "sha256": hex(p.raw)});
        if let Some(g) = p.gzip {
            e["gzip"] = json!({"size": g.len(), "sha256": hex(g)});
        }
        entries.push(e);
    }
    let manifest = serde_json::to_vec(&json!({
        "schema": 1, "index": "index.html", "openapi_sha256": hex(b"api"), "files": entries
    }))
    .unwrap();
    let mut files = vec![UiFile {
        name: "index.html".to_owned(),
        raw: Bytes::from_static(index),
        gzip: index_gz.map(Bytes::from_static),
    }];
    for &i in supply {
        let p = &parts[i];
        files.push(UiFile {
            name: p.name.clone(),
            raw: Bytes::from_static(p.raw),
            gzip: p.gzip.map(Bytes::from_static),
        });
    }
    UiAssets::new(&manifest, files).unwrap()
}

/// The ADR's id, computed here from the parts alone.
fn oracle(parts: &[Part]) -> String {
    let mut lines = String::new();
    for p in parts {
        lines.push_str(&p.name);
        lines.push(' ');
        lines.push_str(&hex(p.raw));
        lines.push('\n');
    }
    hex(lines.as_bytes())[..16].to_owned()
}

fn parts() -> Vec<Part> {
    vec![
        part("app_bg", "wasm", b"\0asm\x01\0\0\0", Some(b"WASMGZ")),
        part("app", "js", b"export {};", Some(b"JSGZ")),
        part("boot", "js", b"import init from \"/assets/app.js\";", None),
        part("style", "css", b"body{}", Some(b"CSSGZ")),
    ]
}

#[test]
fn the_id_matches_the_adr_oracle_and_is_16_lowercase_hex() {
    let ps = parts();
    let ui = build(b"<!doctype html>", None, &ps, &[0, 1, 2, 3]);
    assert_eq!(ui.bundle_id(), oracle(&ps));
    assert_eq!(ui.bundle_id().len(), 16);
    assert!(
        ui.bundle_id()
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
}

#[test]
fn the_id_ignores_the_index_its_gzip_the_parts_gzip_and_the_supply_order() {
    let ps = parts();
    let base = build(b"<!doctype html>", None, &ps, &[0, 1, 2, 3])
        .bundle_id()
        .to_owned();
    // Another index (the one the id is written into) and an index gzip.
    assert_eq!(
        build(
            b"<!doctype html><meta name=wl-bundle>",
            Some(b"IGZ"),
            &ps,
            &[0, 1, 2, 3]
        )
        .bundle_id(),
        base
    );
    // Files supplied in another order.
    assert_eq!(
        build(b"<!doctype html>", None, &ps, &[3, 1, 0, 2]).bundle_id(),
        base
    );
    // The same parts without their gzip variants.
    let plain: Vec<Part> = parts()
        .into_iter()
        .map(|p| Part { gzip: None, ..p })
        .collect();
    assert_eq!(
        build(b"<!doctype html>", None, &plain, &[0, 1, 2, 3]).bundle_id(),
        base
    );
}

#[test]
fn every_part_change_changes_the_id_and_a_single_part_bundle_has_an_id() {
    let ps = parts();
    let base = build(b"<!doctype html>", None, &ps, &[0, 1, 2, 3])
        .bundle_id()
        .to_owned();
    // Changing any one part's content (so its name and digest) changes the id.
    for i in 0..ps.len() {
        let mut changed = parts();
        changed[i] = part("other", "css", b"p{}", None);
        let ui = build(b"<!doctype html>", None, &changed, &[0, 1, 2, 3]);
        assert_ne!(ui.bundle_id(), base, "part {i}");
        assert_eq!(ui.bundle_id(), oracle(&changed));
    }
    // A single part: the id is still the oracle's.
    let one = vec![part("style", "css", b"body{}", None)];
    assert_eq!(
        build(b"<!doctype html>", None, &one, &[0]).bundle_id(),
        oracle(&one)
    );
}
