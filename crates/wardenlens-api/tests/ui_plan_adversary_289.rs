//! Adversary tests for #289: `UiAssets::plan` and `UiAssets::new` share one validation. For
//! every manifest, `plan` refuses exactly when `new` refuses before looking at any file, with the
//! same error, and an accepted plan lists every entry with the manifest sizes.
#![expect(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]

use axum::body::Bytes;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use wardenlens_api::{MAX_MANIFEST_BYTES, UiAssets, UiAssetsError, UiFile, UiFileSpec};

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    for b in Sha256::digest(data) {
        write!(s, "{b:02x}").unwrap();
    }
    s
}

const INDEX: &[u8] = b"<!doctype html>";
const JS: &[u8] = b"js";

fn js_name() -> String {
    format!("app-{}.js", &hex(JS)[..16])
}

fn entry(name: &str, data: &[u8]) -> Value {
    json!({"name": name, "size": data.len(), "sha256": hex(data)})
}

fn manifest(files: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": 1, "index": "index.html", "openapi_sha256": "0".repeat(64), "files": files
    }))
    .unwrap()
}

/// The file set matching the valid manifest.
fn files() -> Vec<UiFile> {
    vec![
        UiFile {
            name: "index.html".to_owned(),
            raw: Bytes::from_static(INDEX),
            gzip: None,
        },
        UiFile {
            name: js_name(),
            raw: Bytes::from_static(JS),
            gzip: None,
        },
    ]
}

fn manifests() -> Vec<(&'static str, Vec<u8>)> {
    let ok = || json!([entry("index.html", INDEX), entry(&js_name(), JS)]);
    let mut big_size = ok();
    big_size[1]["size"] = json!(u64::MAX);
    let mut gz_big = ok();
    gz_big[1]["gzip"] = json!({"size": u64::MAX, "sha256": hex(b"x")});
    let mut extra_field = ok();
    extra_field[1]["mode"] = json!(1);
    let mut upper_digest = ok();
    upper_digest[1]["sha256"] = json!(hex(JS).to_uppercase());
    let mut negative = ok();
    negative[1]["size"] = json!(-1);
    let mut float = ok();
    float[1]["size"] = json!(1.5);
    let mut png_gz = json!([entry("index.html", INDEX)]);
    let png = b"png";
    png_gz
        .as_array_mut()
        .unwrap()
        .push(entry(&format!("i-{}.png", &hex(png)[..16]), png));
    png_gz[1]["gzip"] = json!({"size": 1, "sha256": hex(b"x")});
    let dup = json!([
        entry("index.html", INDEX),
        entry(&js_name(), JS),
        entry(&js_name(), JS)
    ]);
    let no_index = json!([entry(&js_name(), JS)]);
    let mut padded = manifest(&ok());
    padded.resize(MAX_MANIFEST_BYTES + 1, b' ');
    let dup_key = format!(
        "{{\"schema\":1,\"schema\":1,\"index\":\"index.html\",\"openapi_sha256\":\"{}\",\"files\":[]}}",
        "0".repeat(64)
    )
    .into_bytes();
    vec![
        ("valid", manifest(&ok())),
        ("u64::MAX size", manifest(&big_size)),
        ("u64::MAX gzip size", manifest(&gz_big)),
        ("unknown field", manifest(&extra_field)),
        ("uppercase digest", manifest(&upper_digest)),
        ("negative size", manifest(&negative)),
        ("float size", manifest(&float)),
        ("gzip on png", manifest(&png_gz)),
        ("duplicate", manifest(&dup)),
        ("no index", manifest(&no_index)),
        ("over the cap", padded),
        ("duplicate key", dup_key),
        ("empty", Vec::new()),
        ("null", b"null".to_vec()),
        (
            "bom",
            [b"\xef\xbb\xbf".as_slice(), &manifest(&ok())].concat(),
        ),
    ]
}

#[test]
fn plan_refuses_exactly_what_new_refuses_from_the_manifest() {
    for (label, m) in manifests() {
        let plan = UiAssets::plan(&m);
        let new = UiAssets::new(&m, files());
        match (&plan, &new) {
            (Ok(_), Ok(_)) => {}
            (Err(p), Err(n)) => assert_eq!(p, n, "{label}"),
            // `new` may refuse a valid plan only for a file-level reason.
            (Ok(_), Err(n)) => assert!(
                matches!(
                    n,
                    UiAssetsError::MissingFile { .. }
                        | UiAssetsError::UnlistedFile { .. }
                        | UiAssetsError::SizeMismatch { .. }
                        | UiAssetsError::HashMismatch { .. }
                ),
                "{label}: plan accepted, new refused with {n:?}"
            ),
            (Err(p), Ok(_)) => panic!("{label}: plan refused with {p:?}, new accepted"),
        }
    }
}

#[test]
fn a_plan_lists_every_entry_with_the_manifest_sizes() {
    let mut files = json!([entry("index.html", INDEX), entry(&js_name(), JS)]);
    files[0]["gzip"] = json!({"size": 7, "sha256": hex(b"x")});
    let plan = UiAssets::plan(&manifest(&files)).unwrap();
    assert_eq!(
        plan,
        vec![
            UiFileSpec {
                name: "index.html".to_owned(),
                size: u64::try_from(INDEX.len()).unwrap(),
                gzip_size: Some(7),
            },
            UiFileSpec {
                name: js_name(),
                size: u64::try_from(JS.len()).unwrap(),
                gzip_size: None,
            },
        ]
    );
}

#[test]
fn a_bom_or_duplicate_json_key_is_refused_by_both() {
    for (label, m) in manifests() {
        if ["duplicate key", "bom", "empty", "null"].contains(&label) {
            assert!(UiAssets::plan(&m).is_err(), "{label}");
            assert!(UiAssets::new(&m, files()).is_err(), "{label}");
        }
    }
}
