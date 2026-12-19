//! Unit tests: the manifest caps and validation, the path pass-list, content negotiation.
use axum::body::Bytes;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::assets::{
    MAX_ENTRIES, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_TOTAL_BYTES, UiAssets, UiAssetsError,
    UiFile, UiFileSpec,
};
use super::routing::{CLIENT_ROOTS_FILE, Route, route};
use super::serve::accepts_gzip;

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in Sha256::digest(data) {
        write!(out, "{b:02x}").ok();
    }
    out
}

const OPENAPI: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn manifest(files: &[Value]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": 1, "index": "index.html", "openapi_sha256": OPENAPI, "files": files
    }))
    .unwrap()
}

fn index_entry() -> Value {
    json!({"name": "index.html", "size": 5, "sha256": hex(b"<hi/>")})
}

fn index_file() -> UiFile {
    UiFile {
        name: "index.html".to_owned(),
        raw: Bytes::from_static(b"<hi/>"),
        gzip: None,
    }
}

fn hashed_name(stem: &str, ext: &str, data: &[u8]) -> String {
    format!("{stem}-{}.{ext}", &hex(data)[..16])
}

fn entry(name: &str, data: &[u8]) -> Value {
    json!({"name": name, "size": data.len(), "sha256": hex(data)})
}

fn file(name: &str, data: &'static [u8]) -> UiFile {
    UiFile {
        name: name.to_owned(),
        raw: Bytes::from_static(data),
        gzip: None,
    }
}

/// A manifest of `n` entries that all claim `size`, with a valid index first. Names and
/// digests are well formed, so only the caps can refuse it.
fn claimed(n: usize, size: u64) -> Vec<u8> {
    let mut files = vec![index_entry()];
    for i in 0..n.saturating_sub(1) {
        let sha = format!("{i:016x}{}", &OPENAPI[..48]);
        files.push(json!({"name": format!("f{i}-{}.js", &sha[..16]), "size": size, "sha256": sha}));
    }
    manifest(&files)
}

#[test]
fn a_valid_bundle_builds() {
    let js = b"console.log(1)";
    let name = hashed_name("app", "js", js);
    let m = manifest(&[index_entry(), entry(&name, js)]);
    let ui = UiAssets::new(&m, vec![index_file(), file(&name, js)]).unwrap();
    assert!(ui.hashed(&name).is_some());
    assert_eq!(ui.index().content_type, "text/html; charset=utf-8");
    assert!(
        ui.hashed("index.html").is_none(),
        "the index is not an asset"
    );
}

#[test]
fn file_count_cap_is_64() {
    // Caps are checked from the manifest alone: no files are supplied, so only the cap
    // (or the later MissingFile) can speak. 65 -> TooManyFiles, 64 -> past the cap.
    assert_eq!(
        UiAssets::new(&claimed(MAX_ENTRIES + 1, 1), vec![]).unwrap_err(),
        UiAssetsError::TooManyFiles {
            count: MAX_ENTRIES + 1
        }
    );
    assert!(matches!(
        UiAssets::new(&claimed(MAX_ENTRIES, 1), vec![]).unwrap_err(),
        UiAssetsError::MissingFile { .. }
    ));
}

#[test]
fn per_file_cap_is_8_mib_and_is_checked_before_the_sum() {
    let over = MAX_FILE_BYTES + 1;
    assert!(matches!(
        UiAssets::new(&claimed(2, over), vec![]).unwrap_err(),
        UiAssetsError::FileTooLarge { size, .. } if size == over
    ));
    assert!(matches!(
        UiAssets::new(&claimed(2, MAX_FILE_BYTES), vec![]).unwrap_err(),
        UiAssetsError::MissingFile { .. }
    ));
    // A hostile size that would overflow any sum is a per-file refusal, not a wrap.
    assert!(matches!(
        UiAssets::new(&claimed(3, u64::MAX), vec![]).unwrap_err(),
        UiAssetsError::FileTooLarge { .. }
    ));
    // Per-file wins over the sum even when both are exceeded.
    let mut files = vec![index_entry()];
    for i in 0..6_u8 {
        let sha = format!("{i:016x}{}", &OPENAPI[..48]);
        files.push(json!({"name": format!("f{i}-{}.js", &sha[..16]), "size": MAX_FILE_BYTES, "sha256": sha}));
    }
    files
        .push(json!({"name": format!("g-{}.js", &OPENAPI[..16]), "size": over, "sha256": OPENAPI}));
    assert!(matches!(
        UiAssets::new(&manifest(&files), vec![]).unwrap_err(),
        UiAssetsError::FileTooLarge { .. }
    ));
}

#[test]
fn total_cap_is_32_mib_counting_raw_plus_gzip() {
    // index (5) + 3 x 8 MiB: under the cap. A fourth 8 MiB file crosses it by 5 bytes.
    assert!(matches!(
        UiAssets::new(&claimed(4, MAX_FILE_BYTES), vec![]).unwrap_err(),
        UiAssetsError::MissingFile { .. }
    ));
    assert_eq!(
        UiAssets::new(&claimed(5, MAX_FILE_BYTES), vec![]).unwrap_err(),
        UiAssetsError::TotalTooLarge
    );
    // Exactly the cap passes: index 5 + 3 x 8 MiB + (8 MiB - 5).
    let mut files = vec![index_entry()];
    for i in 0..4_u8 {
        let size = if i == 3 {
            MAX_FILE_BYTES - 5
        } else {
            MAX_FILE_BYTES
        };
        let sha = format!("{i:016x}{}", &OPENAPI[..48]);
        files.push(json!({"name": format!("f{i}-{}.js", &sha[..16]), "size": size, "sha256": sha}));
    }
    assert_eq!(MAX_TOTAL_BYTES, 4 * MAX_FILE_BYTES);
    assert!(matches!(
        UiAssets::new(&manifest(&files), vec![]).unwrap_err(),
        UiAssetsError::MissingFile { .. }
    ));
    // The gzip sizes count: 5 + 3 x 8 MiB + (8 MiB - 6) raw is 32 MiB - 1.
    let total_with_gzip = |gz: u64| {
        let sha = format!("{:016x}{}", 9, &OPENAPI[..48]);
        let mut files = vec![index_entry()];
        for i in 0..3_u8 {
            let s = format!("{i:016x}{}", &OPENAPI[..48]);
            files.push(json!({"name": format!("f{i}-{}.js", &s[..16]), "size": MAX_FILE_BYTES, "sha256": s}));
        }
        files.push(
            json!({"name": format!("g-{}.js", &sha[..16]), "size": MAX_FILE_BYTES - 6,
            "sha256": sha, "gzip": {"size": gz, "sha256": OPENAPI}}),
        );
        UiAssets::new(&manifest(&files), vec![]).unwrap_err()
    };
    assert!(matches!(
        total_with_gzip(1),
        UiAssetsError::MissingFile { .. }
    ));
    assert_eq!(total_with_gzip(2), UiAssetsError::TotalTooLarge);
}

#[test]
fn gzip_size_is_capped_per_file_too() {
    let sha = format!("{:016x}{}", 1, &OPENAPI[..48]);
    let files = [
        index_entry(),
        json!({"name": format!("g-{}.js", &sha[..16]), "size": 1, "sha256": sha,
            "gzip": {"size": MAX_FILE_BYTES + 1, "sha256": OPENAPI}}),
    ];
    assert!(matches!(
        UiAssets::new(&manifest(&files), vec![]).unwrap_err(),
        UiAssetsError::FileTooLarge { .. }
    ));
}

#[test]
fn manifest_size_cap_is_64_kib() {
    let mut m = manifest(&[index_entry()]);
    m.resize(MAX_MANIFEST_BYTES, b' ');
    assert!(UiAssets::new(&m, vec![index_file()]).is_ok());
    m.push(b' ');
    assert_eq!(
        UiAssets::new(&m, vec![index_file()]).unwrap_err(),
        UiAssetsError::ManifestTooLarge {
            len: MAX_MANIFEST_BYTES + 1
        }
    );
}

#[test]
fn manifest_schema_is_strict() {
    let ok = json!({"schema": 1, "index": "index.html", "openapi_sha256": OPENAPI,
        "files": [index_entry()]});
    let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut with = |label, f: &dyn Fn(&mut Value)| {
        let mut v = ok.clone();
        f(&mut v);
        cases.push((label, serde_json::to_vec(&v).unwrap()));
    };
    with("unknown top-level field", &|v| v["extra"] = json!(1));
    with("unknown entry field", &|v| {
        v["files"][0]["mime"] = json!("x");
    });
    with("wrong type", &|v| v["files"][0]["size"] = json!("5"));
    with("negative size", &|v| v["files"][0]["size"] = json!(-1));
    with("missing field", &|v| {
        v.as_object_mut().unwrap().remove("openapi_sha256");
    });
    cases.push(("not json", b"nope".to_vec()));
    cases.push((
        "duplicate field",
        br#"{"schema":1,"schema":1,"index":"index.html","openapi_sha256":"","files":[]}"#.to_vec(),
    ));
    for (label, m) in cases {
        assert!(
            matches!(
                UiAssets::new(&m, vec![index_file()]),
                Err(UiAssetsError::ManifestInvalid(_))
            ),
            "{label}"
        );
    }
}

#[test]
fn schema_index_and_digest_rules() {
    let build = |f: &dyn Fn(&mut Value)| {
        let mut v = json!({"schema": 1, "index": "index.html", "openapi_sha256": OPENAPI,
            "files": [index_entry()]});
        f(&mut v);
        UiAssets::new(&serde_json::to_vec(&v).unwrap(), vec![index_file()])
    };
    assert_eq!(
        build(&|v| v["schema"] = json!(2)).unwrap_err(),
        UiAssetsError::UnsupportedSchema(2)
    );
    assert_eq!(
        build(&|v| v["index"] = json!("other.html")).unwrap_err(),
        UiAssetsError::BadIndex
    );
    assert_eq!(
        build(&|v| v["files"] = json!([])).unwrap_err(),
        UiAssetsError::BadIndex
    );
    for bad in [
        "",
        "ABCD",
        &OPENAPI[..63],
        &format!("{OPENAPI}0"),
        &OPENAPI.replace('0', "G"),
    ] {
        assert!(
            matches!(
                build(&|v| v["openapi_sha256"] = json!(bad)),
                Err(UiAssetsError::BadDigest { .. })
            ),
            "openapi digest {bad:?}"
        );
    }
    let upper = hex(b"<hi/>").to_uppercase();
    assert!(matches!(
        build(&|v| v["files"][0]["sha256"] = json!(upper)),
        Err(UiAssetsError::BadDigest { .. })
    ));
}

#[test]
fn asset_names_follow_the_pattern() {
    let data: &'static [u8] = b"x";
    let h = &hex(data)[..16];
    let too_long = format!("{}-{h}.js", "a".repeat(96 - 16 - 4 + 1));
    let bad: Vec<(String, &str)> = vec![
        (format!("app-{h}.JS"), "upper-case extension"),
        (format!("App-{h}.js"), "upper-case stem"),
        (format!("app-{}.js", h.to_uppercase()), "upper-case hash"),
        (format!("../app-{h}.js"), "traversal"),
        (format!("sub/app-{h}.js"), "slash"),
        (format!("app-{h}.js\0"), "NUL"),
        (format!("app-{h}.tar.js"), "second dot"),
        (format!("app-{h}"), "no extension"),
        (format!("-{h}.js"), "empty prefix"),
        (format!("a-b-{h}.js"), "hyphen in prefix"),
        (format!("app-{}.js", &h[..15]), "short hash"),
        (format!("app-{h}0.js"), "long hash"),
        (".js".to_owned(), "dot only"),
        (too_long, "97 bytes"),
    ];
    for (name, why) in bad {
        let m = manifest(&[index_entry(), entry(&name, data)]);
        let got = UiAssets::new(&m, vec![index_file(), file(&name, data)]);
        // An upper-case or NUL-suffixed extension is refused as an unknown extension; every other row is a name.
        let refused = matches!(got, Err(UiAssetsError::BadName { .. }))
            || (["upper-case extension", "NUL"].contains(&why)
                && matches!(got, Err(UiAssetsError::UnsupportedExtension { .. })));
        assert!(refused, "{why}: {got:?}");
    }
    // A 96-byte name is accepted; 96 is the limit.
    let name = format!("{}-{h}.js", "a".repeat(96 - 1 - 16 - 3));
    assert_eq!(name.len(), 96);
    let m = manifest(&[index_entry(), entry(&name, data)]);
    UiAssets::new(&m, vec![index_file(), file(&name, data)]).unwrap();
}

#[test]
fn extensions_come_from_the_fixed_table() {
    let data: &'static [u8] = b"x";
    for ext in ["js", "wasm", "css", "svg", "png", "ico", "woff2"] {
        let name = hashed_name("a", ext, data);
        let m = manifest(&[index_entry(), entry(&name, data)]);
        UiAssets::new(&m, vec![index_file(), file(&name, data)]).unwrap();
    }
    for ext in ["html", "txt", "map", "json", "gz", "exe"] {
        let name = hashed_name("a", ext, data);
        let m = manifest(&[index_entry(), entry(&name, data)]);
        let got = UiAssets::new(&m, vec![index_file(), file(&name, data)]);
        assert!(
            matches!(got, Err(UiAssetsError::UnsupportedExtension { .. })),
            "{ext}: {got:?}"
        );
    }
}

#[test]
fn content_types_follow_the_table() {
    let data: &'static [u8] = b"x";
    let expect = [
        ("js", "text/javascript; charset=utf-8"),
        ("wasm", "application/wasm"),
        ("css", "text/css; charset=utf-8"),
        ("svg", "image/svg+xml"),
        ("png", "image/png"),
        ("ico", "image/vnd.microsoft.icon"),
        ("woff2", "font/woff2"),
    ];
    for (ext, ct) in expect {
        let name = hashed_name("a", ext, data);
        let m = manifest(&[index_entry(), entry(&name, data)]);
        let ui = UiAssets::new(&m, vec![index_file(), file(&name, data)]).unwrap();
        assert_eq!(ui.hashed(&name).unwrap().content_type, ct, "{ext}");
    }
}

#[test]
fn name_hash_must_be_the_sha256_prefix() {
    let data: &'static [u8] = b"x";
    let name = format!("app-{}.js", "0".repeat(16));
    let m = manifest(&[index_entry(), entry(&name, data)]);
    assert!(matches!(
        UiAssets::new(&m, vec![index_file(), file(&name, data)]),
        Err(UiAssetsError::NameHashMismatch { .. })
    ));
}

#[test]
fn files_are_verified_against_the_manifest() {
    let data: &'static [u8] = b"x";
    let name = hashed_name("app", "js", data);
    let m = manifest(&[index_entry(), entry(&name, data)]);
    let ok = || vec![index_file(), file(&name, data)];
    assert!(UiAssets::new(&m, ok()).is_ok());
    // Same length, different bytes.
    assert!(matches!(
        UiAssets::new(&m, vec![index_file(), file(&name, b"y")]),
        Err(UiAssetsError::HashMismatch { .. })
    ));
    // Different length.
    assert!(matches!(
        UiAssets::new(&m, vec![index_file(), file(&name, b"xx")]),
        Err(UiAssetsError::SizeMismatch { .. })
    ));
    // Missing file.
    assert!(matches!(
        UiAssets::new(&m, vec![index_file()]),
        Err(UiAssetsError::MissingFile { .. })
    ));
    // Unlisted extra file.
    let mut extra = ok();
    extra.push(file("zzz-0123456789abcdef.js", b"z"));
    assert!(matches!(
        UiAssets::new(&m, extra),
        Err(UiAssetsError::UnlistedFile { .. })
    ));
    // The same file supplied twice.
    let mut twice = ok();
    twice.push(file(&name, data));
    assert!(matches!(
        UiAssets::new(&m, twice),
        Err(UiAssetsError::DuplicateName { .. })
    ));
}

#[test]
fn duplicate_manifest_names_are_refused() {
    let data: &'static [u8] = b"x";
    let name = hashed_name("app", "js", data);
    let m = manifest(&[index_entry(), entry(&name, data), entry(&name, data)]);
    assert!(matches!(
        UiAssets::new(&m, vec![index_file(), file(&name, data)]),
        Err(UiAssetsError::DuplicateName { .. })
    ));
}

#[test]
fn gzip_variants_are_verified_both_ways() {
    let data: &'static [u8] = b"body { }";
    let gz: &'static [u8] = b"not really gzip";
    let name = hashed_name("app", "css", data);
    let mut e = entry(&name, data);
    e["gzip"] = json!({"size": gz.len(), "sha256": hex(gz)});
    let m = manifest(&[index_entry(), e]);
    let with_gz = |bytes: &'static [u8]| UiFile {
        name: name.clone(),
        raw: Bytes::from_static(data),
        gzip: Some(Bytes::from_static(bytes)),
    };
    let ui = UiAssets::new(&m, vec![index_file(), with_gz(gz)]).unwrap();
    assert!(ui.hashed(&name).unwrap().gzip.is_some());
    // Described but not supplied.
    assert!(matches!(
        UiAssets::new(&m, vec![index_file(), file(&name, data)]),
        Err(UiAssetsError::MissingFile { .. })
    ));
    // Supplied but not described.
    let m2 = manifest(&[index_entry(), entry(&name, data)]);
    assert!(matches!(
        UiAssets::new(&m2, vec![index_file(), with_gz(gz)]),
        Err(UiAssetsError::UnlistedFile { .. })
    ));
    // Wrong gzip bytes.
    assert!(matches!(
        UiAssets::new(&m, vec![index_file(), with_gz(b"not really gZip")]),
        Err(UiAssetsError::HashMismatch { .. })
    ));
}

#[test]
fn error_messages_cap_hostile_names() {
    let long = "A".repeat(10_000);
    let m = manifest(&[
        index_entry(),
        json!({"name": long, "size": 1, "sha256": OPENAPI}),
    ]);
    let msg = UiAssets::new(&m, vec![index_file()])
        .unwrap_err()
        .to_string();
    assert!(msg.len() < 400, "{}", msg.len());
}

#[test]
fn routing_table() {
    use Route::{Asset, Index, NotFound};
    let table: &[(&str, Route<'_>)] = &[
        ("/", Index),
        ("/live", Index),
        ("/login", Index),
        ("/settings", Index),
        ("/cameras/cam-1", Index),
        ("/archive/cam-1/2026-11-29T10:00:00+02:00", Index),
        ("/recent/a_b.c~d:e+f", Index),
        (
            "/assets/app-0123456789abcdef.js",
            Asset("app-0123456789abcdef.js"),
        ),
        ("/assets/", Asset("")),
        ("/assets/index.html", Asset("index.html")),
        // everything else
        ("", NotFound),
        ("live", NotFound),
        ("/live/", NotFound),
        ("//live", NotFound),
        ("/live//a", NotFound),
        ("/live/a/", NotFound),
        ("/live/a/b/c", NotFound),
        ("/LIVE", NotFound),
        ("/Live", NotFound),
        ("/nope", NotFound),
        ("/api", NotFound),
        ("/api/v1/x", NotFound),
        ("/assets", NotFound),
        ("/index.html", NotFound),
        ("/live/.", NotFound),
        ("/live/..", NotFound),
        ("/live/a/..", NotFound),
        ("/live/../x", NotFound),
        ("/live/%2e%2e", NotFound),
        ("/live/a%2fb", NotFound),
        ("/live/a%2Fb", NotFound),
        ("/live/a%00", NotFound),
        ("/live/a\0", NotFound),
        ("/\0", NotFound),
        ("/live\0", NotFound),
        ("/live/a\\b", NotFound),
        ("/live/a b", NotFound),
        ("/live/a;b", NotFound),
        ("/live/é", NotFound),
        ("/live/%", NotFound),
        ("/../live", NotFound),
        ("/./live", NotFound),
    ];
    for (path, want) in table {
        assert_eq!(&route(path), want, "{path:?}");
    }
    let seg64 = "a".repeat(64);
    assert_eq!(route(&format!("/live/{seg64}")), Index);
    assert_eq!(route(&format!("/live/{seg64}a")), NotFound);
    assert_eq!(route(&format!("/live/{seg64}/{seg64}")), Index);
}

#[test]
fn every_non_ascii_or_special_byte_is_refused_in_dynamic_segments() {
    for b in 0..=255_u8 {
        let c = char::from(b);
        let allowed = c.is_ascii_alphanumeric() || "._~:+-".contains(c);
        let path = format!("/live/a{c}b");
        if c == '/' {
            continue; // a segment separator, covered by the table
        }
        let want = if allowed {
            Route::Index
        } else {
            Route::NotFound
        };
        assert_eq!(route(&path), want, "byte {b:#04x}");
    }
}

#[test]
fn route_file_is_well_formed() {
    assert!(CLIENT_ROOTS_FILE.ends_with('\n'));
    assert!(!CLIENT_ROOTS_FILE.contains('\r'));
    let lines: Vec<&str> = CLIENT_ROOTS_FILE.lines().collect();
    assert_ne!(lines.len(), 0);
    let mut sorted = lines.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(lines, sorted, "sorted, unique");
    for line in &lines {
        assert!(
            (1..=16).contains(&line.len()) && line.bytes().all(|b| b.is_ascii_lowercase()),
            "{line:?}"
        );
        assert!(!["api", "assets"].contains(line), "{line}");
    }
    assert_eq!(
        lines,
        ["archive", "cameras", "live", "login", "recent", "settings"]
    );
    let on_disk = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui-routes.txt"),
    )
    .unwrap();
    assert_eq!(on_disk, CLIENT_ROOTS_FILE);
}

#[test]
fn accept_encoding_table() {
    let table: &[(&str, bool)] = &[
        ("gzip", true),
        ("GZIP", true),
        ("x-gzip", true),
        ("X-Gzip", true),
        ("deflate, gzip", true),
        ("br;q=1.0, gzip;q=0.5", true),
        (" gzip ; q=0.001 ", true),
        ("gzip;q=1", true),
        ("gzip;q=1.000", true),
        ("*", true),
        ("*;q=0.1", true),
        ("br, *", true),
        ("gzip;q=0.0, x-gzip", true),
        ("gzip, gzip;q=0", true),
        ("gzip;q=0, gzip;q=0", false),
        ("", false),
        ("identity", false),
        ("br, deflate", false),
        ("gzip;q=0", false),
        ("gzip;q=0.000", false),
        ("gzip ; Q=0", false),
        ("x-gzip;q=0", false),
        ("*;q=0", false),
        ("gzip;q=0, *", false),
        ("*, gzip;q=0", false),
        ("gzip;q=garbage", false),
        ("gzip;q=2", false),
        ("gzip;q=1.5", false),
        ("gzip;q=0.0001", false),
        ("gzip;q=", false),
        ("gzipx", false),
        ("xgzip", false),
        ("gz", false),
        (",,,", false),
    ];
    for (value, want) in table {
        assert_eq!(accepts_gzip(value), *want, "{value:?}");
    }
}

#[test]
fn manifest_invalid_never_echoes_input_text() {
    let hostile = "SECRETFIELD".repeat(1000);
    let m = format!(
        r#"{{"schema":1,"index":"index.html","openapi_sha256":"{OPENAPI}","files":[],"{hostile}":1}}"#
    );
    let msg = UiAssets::new(m.as_bytes(), vec![]).unwrap_err().to_string();
    assert!(!msg.contains("SECRETFIELD"), "{msg}");
    assert!(msg.len() < 200, "{}", msg.len());
    let msg = UiAssets::new(b"{\"schema\": nope}", vec![])
        .unwrap_err()
        .to_string();
    assert!(!msg.contains("nope"), "{msg}");
}

#[test]
fn gzip_is_only_allowed_for_compressible_types() {
    let data: &'static [u8] = b"x";
    let gz: &'static [u8] = b"gz";
    for (ext, allowed) in [
        ("js", true),
        ("wasm", true),
        ("css", true),
        ("svg", true),
        ("png", false),
        ("ico", false),
        ("woff2", false),
    ] {
        let name = hashed_name("a", ext, data);
        let mut e = entry(&name, data);
        e["gzip"] = json!({"size": gz.len(), "sha256": hex(gz)});
        let m = manifest(&[index_entry(), e]);
        let files = vec![
            index_file(),
            UiFile {
                name: name.clone(),
                raw: Bytes::from_static(data),
                gzip: Some(Bytes::from_static(gz)),
            },
        ];
        let got = UiAssets::new(&m, files);
        if allowed {
            assert!(got.is_ok(), "{ext}: {got:?}");
        } else {
            assert!(
                matches!(got, Err(UiAssetsError::GzipNotAllowed { .. })),
                "{ext}: {got:?}"
            );
        }
    }
}

#[test]
fn plan_lists_names_and_claimed_sizes_and_refuses_what_new_refuses() {
    let js = b"console.log(1)";
    let name = hashed_name("app", "js", js);
    let m = manifest(&[index_entry(), entry(&name, js)]);
    assert_eq!(
        UiAssets::plan(&m).unwrap(),
        vec![
            UiFileSpec {
                name: "index.html".to_owned(),
                size: 5,
                gzip_size: None
            },
            UiFileSpec {
                name,
                size: u64::try_from(js.len()).unwrap(),
                gzip_size: None
            },
        ]
    );
    // The same refusals as `new`, from the manifest alone and before any file exists.
    assert!(matches!(
        UiAssets::plan(&claimed(2, MAX_FILE_BYTES + 1)).unwrap_err(),
        UiAssetsError::FileTooLarge { .. }
    ));
    assert!(matches!(
        UiAssets::plan(&claimed(MAX_ENTRIES + 1, 1)).unwrap_err(),
        UiAssetsError::TooManyFiles { .. }
    ));
    let dotdot = manifest(&[index_entry(), entry("../x-0123456789abcdef.js", js)]);
    assert!(matches!(
        UiAssets::plan(&dotdot).unwrap_err(),
        UiAssetsError::BadName { .. }
    ));
    assert!(UiAssets::plan(&vec![b' '; MAX_MANIFEST_BYTES + 1]).is_err());
}

/// ADR 0010 section 9: the first 16 hex digits of the SHA-256 of `<name> <sha256>\n` for every
/// entry but the index, in manifest order. The literals were computed outside this crate.
#[test]
fn the_bundle_id_is_the_adr_hash_of_the_non_index_entries_in_manifest_order() {
    let (js, css) = (b"console.log(1)".as_slice(), b"body{}".as_slice());
    let (jn, cn) = (
        hashed_name("app", "js", js),
        hashed_name("style", "css", css),
    );
    let build = |entries: &[Value]| {
        let m = manifest(entries);
        UiAssets::new(
            &m,
            vec![
                index_file(),
                UiFile {
                    name: jn.clone(),
                    raw: Bytes::copy_from_slice(js),
                    gzip: None,
                },
                UiFile {
                    name: cn.clone(),
                    raw: Bytes::copy_from_slice(css),
                    gzip: None,
                },
            ],
        )
        .unwrap()
    };
    let (j, c) = (entry(&jn, js), entry(&cn, css));
    // The index sits first, between and last: it is never in the hash.
    assert_eq!(
        build(&[index_entry(), j.clone(), c.clone()]).bundle_id(),
        "a237a097fc793472"
    );
    assert_eq!(
        build(&[j.clone(), index_entry(), c.clone()]).bundle_id(),
        "a237a097fc793472"
    );
    assert_eq!(
        build(&[j.clone(), c.clone(), index_entry()]).bundle_id(),
        "a237a097fc793472"
    );
    // Manifest order matters.
    assert_eq!(
        build(&[index_entry(), c, j]).bundle_id(),
        "a7ea5c61d7094db2"
    );
}

mod asset_deadline_737 {
    //! `serve` starts the total deadline of a public asset response through the connection's
    //! control handle (ADR 0010 section 5, #344), and the response body carries the guard.
    use std::time::Duration;

    use axum::body::{Body, Bytes};
    use axum::extract::Request;
    use axum::http::Method;
    use http_body_util::BodyExt as _;

    use super::{UiAssets, index_entry, index_file, manifest};
    use crate::connection::{ConnectionEnd, connection_control};
    use crate::ui::serve::serve;

    const LIMIT: Duration = Duration::from_secs(120);

    fn ui() -> UiAssets {
        UiAssets::new(&manifest(&[index_entry()]), vec![index_file()]).unwrap()
    }

    fn request(method: Method, path: &str) -> (Request, ConnectionEnd) {
        let (control, end) = connection_control(LIMIT);
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(control);
        (req, end)
    }

    async fn aborted_within(end: &mut ConnectionEnd, wait: Duration) -> bool {
        tokio::time::timeout(wait, end.aborted()).await.is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn a_response_body_still_alive_after_the_deadline_aborts_the_connection() {
        let ui = ui();
        let (req, mut end) = request(Method::GET, "/");
        let resp = serve(Some(&ui), &req);
        assert!(!aborted_within(&mut end, Duration::from_secs(119)).await);
        assert!(aborted_within(&mut end, Duration::from_secs(2)).await);
        drop(resp);
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_dropped_in_time_cancels_the_deadline_and_still_carries_the_bytes() {
        let ui = ui();
        let (req, mut end) = request(Method::GET, "/");
        let resp = serve(Some(&ui), &req);
        let got = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(got, Bytes::from_static(b"<hi/>"));
        assert!(!aborted_within(&mut end, LIMIT * 3).await);
    }

    #[tokio::test(start_paused = true)]
    async fn head_and_non_asset_answers_start_no_deadline() {
        let ui = ui();
        for (method, path) in [
            (Method::HEAD, "/"),
            (Method::GET, "/nope/x/y"),
            (Method::POST, "/"),
            (Method::GET, "/assets/missing-0000000000000000.js"),
        ] {
            let (req, mut end) = request(method.clone(), path);
            let resp = serve(Some(&ui), &req);
            assert!(
                !aborted_within(&mut end, LIMIT * 3).await,
                "{method} {path} started a deadline"
            );
            drop(resp);
        }
    }

    fn ui_of(n: usize) -> UiAssets {
        use super::{UiFile, entry};
        let data = vec![b'z'; n];
        let mut e = entry("index.html", &data);
        e["name"] = "index.html".into();
        UiAssets::new(
            &manifest(&[e]),
            vec![UiFile {
                name: "index.html".to_owned(),
                raw: Bytes::from(data),
                gzip: None,
            }],
        )
        .unwrap()
    }

    /// The body is a run of `CHUNK`-sized frames (the last one shorter), its `size_hint` is
    /// exact at every step and it reports the end of the stream only once the last chunk is
    /// taken, so the guard it holds lives until hyper has taken the last chunk. Sizes around the
    /// chunk boundary: -1, exact, +1, a multiple and a multiple +1.
    #[tokio::test(start_paused = true)]
    async fn a_body_is_chunked_and_ends_only_after_its_last_chunk() {
        use crate::ui::serve::CHUNK;
        use http_body::Body as _;
        for (n, frames) in [
            (1, 1),
            (CHUNK - 1, 1),
            (CHUNK, 1),
            (CHUNK + 1, 2),
            (3 * CHUNK, 3),
            (3 * CHUNK + 1, 4),
        ] {
            let ui = ui_of(n);
            let (req, mut end) = request(Method::GET, "/");
            let mut body = serve(Some(&ui), &req).into_body();
            let mut sizes = Vec::new();
            let mut left = n;
            loop {
                assert_eq!(
                    body.size_hint().exact(),
                    Some(u64::try_from(left).unwrap()),
                    "n {n}"
                );
                assert_eq!(body.is_end_stream(), left == 0, "n {n}, left {left}");
                // Before the last chunk is taken the guard is alive: a deadline would fire.
                let Some(frame) = body.frame().await else {
                    break;
                };
                let data = frame.unwrap().into_data().unwrap();
                left -= data.len();
                sizes.push(data.len());
            }
            assert_eq!(sizes.len(), frames, "n {n}: {sizes:?}");
            assert!(sizes.iter().all(|s| *s <= CHUNK && *s > 0), "n {n}");
            assert_eq!(sizes.iter().sum::<usize>(), n);
            assert!(!aborted_within(&mut end, LIMIT / 2).await, "n {n}");
            drop(body);
        }
    }

    /// The guard is alive while chunks are still to be taken: a body held mid-way past the
    /// deadline aborts the connection; the same body taken to its end in time does not.
    #[tokio::test(start_paused = true)]
    async fn the_guard_lives_until_the_last_chunk_is_taken() {
        use crate::ui::serve::CHUNK;
        let ui = ui_of(4 * CHUNK);
        let (req, mut end) = request(Method::GET, "/");
        let mut body = serve(Some(&ui), &req).into_body();
        for _ in 0..3 {
            assert!(body.frame().await.is_some());
        }
        // Three of four chunks taken, the fourth not: still guarded.
        assert!(aborted_within(&mut end, LIMIT + Duration::from_secs(1)).await);
        drop(body);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_without_a_control_handle_is_served_without_a_deadline() {
        let ui = ui();
        let req = Request::builder().uri("/").body(Body::empty()).unwrap();
        let resp = serve(Some(&ui), &req);
        assert_eq!(resp.status(), 200);
        let got = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(got, Bytes::from_static(b"<hi/>"));
    }
}

mod asset_deadline_adv_737;
