//! Adversary tests for #288 (ADR 0010 sections 4 and 5): the auth boundary under path
//! tricks, the header set on layer-built responses, HEAD and gzip framing, and the
//! `UiAssets` caps at their exact boundaries.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{
    MAX_ENTRIES, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, UiAssets, UiAssetsError, UiFile,
    router_with_ui,
};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, StorageStatusError};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};

#[derive(Default)]
struct Store(Mutex<HashMap<String, TokenRecord>>);

impl TokenStore for Store {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let out = self
            .0
            .lock()
            .map(|m| m.get(id.as_str()).cloned())
            .map_err(|_| TokenStoreError::Failed);
        std::future::ready(out)
    }
}

/// A directory with one camera, or one whose `list` never completes (to reach the 408).
struct Dir {
    hang: bool,
}

impl CameraDirectory for Dir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        let hang = self.hang;
        async move {
            if hang {
                std::future::pending::<()>().await;
            }
            Ok(Vec::new())
        }
    }
    fn get(
        &self,
        _id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(None))
    }
}

struct NoStatus;

impl CameraStatus for NoStatus {
    fn status(&self, _id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(None)
    }
}

struct NoStorage;

impl StorageStatus for NoStorage {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(StorageSnapshot::initial()))
    }
}

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in Sha256::digest(data) {
        write!(out, "{b:02x}").ok();
    }
    out
}

const INDEX: &[u8] = b"<!doctype html><title>adv</title>";
const INDEX_GZ: &[u8] = b"GZ-INDEX-BYTES";
const JS: &[u8] = b"export const adv = 1;";
const JS_GZ: &[u8] = b"GZJS";
const OPENAPI: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn js_name() -> String {
    format!("adv-{}.js", &hex(JS)[..16])
}

fn manifest(files: &[Value]) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": 1, "index": "index.html", "openapi_sha256": OPENAPI, "files": files
    }))
    .unwrap()
}

fn index_entry() -> Value {
    json!({"name": "index.html", "size": INDEX.len(), "sha256": hex(INDEX),
           "gzip": {"size": INDEX_GZ.len(), "sha256": hex(INDEX_GZ)}})
}

fn index_file() -> UiFile {
    UiFile {
        name: "index.html".to_owned(),
        raw: Bytes::from_static(INDEX),
        gzip: Some(Bytes::from_static(INDEX_GZ)),
    }
}

fn bundle() -> UiAssets {
    let m = manifest(&[
        index_entry(),
        json!({"name": js_name(), "size": JS.len(), "sha256": hex(JS),
               "gzip": {"size": JS_GZ.len(), "sha256": hex(JS_GZ)}}),
    ]);
    UiAssets::new(
        &m,
        vec![
            index_file(),
            UiFile {
                name: js_name(),
                raw: Bytes::from_static(JS),
                gzip: Some(Bytes::from_static(JS_GZ)),
            },
        ],
    )
    .unwrap()
}

fn app(hang: bool) -> (Router, String) {
    let store = Store::default();
    let token = Token::generate().unwrap();
    store.0.lock().unwrap().insert(
        token.id().to_string(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: wardenlens_core::user::Role::Viewer,
        },
    );
    let app = router_with_ui(
        Arc::new(store),
        Dir { hang },
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
        bundle(),
    );
    (app, format!("Bearer {}", token.expose()))
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Bytes) {
    let mut b = Request::builder().method(method).uri(path);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = app
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = resp.into_parts();
    (
        parts.status,
        parts.headers,
        body.collect().await.unwrap().to_bytes(),
    )
}

const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; media-src blob:; connect-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

fn assert_header_set(h: &HeaderMap, what: &str, hsts: bool) {
    let expect = [
        ("content-security-policy", CSP),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
    ];
    for (name, value) in expect {
        let all: Vec<_> = h.get_all(name).iter().collect();
        assert_eq!(all.len(), 1, "{what}: exactly one {name}");
        assert_eq!(all[0], value, "{what}: {name}");
    }
    let hsts_all: Vec<_> = h.get_all("strict-transport-security").iter().collect();
    if hsts {
        assert_eq!(hsts_all.len(), 1, "{what}: hsts");
        assert_eq!(hsts_all[0], "max-age=86400", "{what}: hsts");
    } else {
        assert!(hsts_all.is_empty(), "{what}: no hsts");
    }
}

/// Every spelling of an authenticated API path that is not the exact `/api/` prefix never
/// returns an API body, with or without a token; the exact prefix with traversal tricks stays
/// behind auth.
#[tokio::test]
async fn path_tricks_never_reach_the_api_without_auth() {
    let (app, auth) = app(false);
    let (status, _, real) = send(
        &app,
        Method::GET,
        "/api/v1/cameras",
        &[("authorization", &auth)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let outside = [
        "//api/v1/cameras",
        "/API/v1/cameras",
        "/Api/v1/cameras",
        "/%61pi/v1/cameras",
        "/%2fapi/v1/cameras",
        "/./api/v1/cameras",
        "/x/../api/v1/cameras",
        "/assets/../api/v1/cameras",
        "/live/../api/v1/cameras",
        "/api",
        "/api%2fv1/cameras",
        "/api\\v1\\cameras",
        "/%00/api/v1/cameras",
        "/api;/v1/cameras",
    ];
    for p in outside {
        for creds in [None, Some(auth.as_str())] {
            let headers: Vec<(&str, &str)> =
                creds.map(|c| ("authorization", c)).into_iter().collect();
            let Ok(req) = Request::builder().uri(p).body(Body::empty()) else {
                continue; // http refuses the URI: hyper would answer it, never the router
            };
            drop(req);
            let (status, h, body) = send(&app, Method::GET, p, &headers).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{p} {creds:?}");
            assert_ne!(body, real, "{p}");
            assert_eq!(
                h.get("cache-control").unwrap(),
                "no-store",
                "{p}: a 404 outside /api/ is never cached"
            );
        }
    }
    let inside = [
        "/api/../api/v1/cameras",
        "/api/./v1/cameras",
        "/api//v1/cameras",
        "/api/v1/cameras/",
        "/api/v1/./cameras",
        "/api/v1/%63ameras",
        "/api/v1/CAMERAS",
        "/api/v1/health/../cameras",
        "/api/",
    ];
    for p in inside {
        let (status, h, body) = send(&app, Method::GET, p, &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{p}");
        assert_ne!(body, real, "{p}");
        assert_eq!(h.get("cache-control").unwrap(), "no-store", "{p}");
    }
}

/// The 408 of the timeout layer is built inside the header layer: it carries the full set and
/// `no-store` on an API path.
#[tokio::test(start_paused = true)]
async fn timeout_408_carries_the_header_set() {
    let (app, auth) = app(true);
    let (status, h, _) = send(
        &app,
        Method::GET,
        "/api/v1/cameras",
        &[("authorization", &auth), ("host", "nvr.example.invalid")],
    )
    .await;
    assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
    assert_header_set(&h, "408", true);
    assert_eq!(h.get("cache-control").unwrap(), "no-store");
}

/// The body-limit 413 on a UI path (not only on /api/) carries the header set.
#[tokio::test]
async fn body_limit_413_on_a_ui_path_carries_the_header_set() {
    let (app, _) = app(false);
    for path in ["/", "/live", "/nope"] {
        let req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::HOST, "nvr.example.invalid")
            .header(header::CONTENT_LENGTH, "1000000")
            .body(Body::from(vec![0_u8; 1_000_000]))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_header_set(resp.headers(), path, true);
    }
}

/// HSTS: no Host at all is not local (sent); hosts that only look local are not local.
#[tokio::test]
async fn hsts_host_heuristic_edges() {
    let (app, _) = app(false);
    let (_, h, _) = send(&app, Method::GET, "/", &[]).await;
    assert_header_set(&h, "no host", true);
    for host in [
        "localhost.example.invalid",
        "127.0.0.1.example.invalid",
        "evil-localhost",
        "[2001:db8::1]:8080",
        "192.168.1.10:8080",
    ] {
        let (_, h, _) = send(&app, Method::GET, "/", &[("host", host)]).await;
        assert_header_set(&h, host, true);
    }
    for host in ["[0:0:0:0:0:0:0:1]:8080", "127.0.0.2", "LocalHost:1"] {
        let (_, h, _) = send(&app, Method::GET, "/", &[("host", host)]).await;
        assert_header_set(&h, host, false);
    }
}

/// HEAD on an asset: no body, Content-Length of the representation a GET would send, the
/// same Content-Encoding and Vary as GET.
#[tokio::test]
async fn head_matches_get_framing() {
    let (app, _) = app(false);
    let path = format!("/assets/{}", js_name());
    for ae in [None, Some("gzip"), Some("gzip;q=0"), Some("identity")] {
        let headers: Vec<(&str, &str)> = ae.map(|v| ("accept-encoding", v)).into_iter().collect();
        let (gs, gh, gb) = send(&app, Method::GET, &path, &headers).await;
        let (hs, hh, hb) = send(&app, Method::HEAD, &path, &headers).await;
        assert_eq!(gs, StatusCode::OK);
        assert_eq!(hs, StatusCode::OK);
        assert!(hb.is_empty(), "{ae:?}");
        assert_eq!(
            hh.get("content-length").unwrap(),
            &gb.len().to_string(),
            "{ae:?}"
        );
        for name in ["content-type", "content-encoding", "vary", "cache-control"] {
            assert_eq!(gh.get(name), hh.get(name), "{ae:?} {name}");
        }
    }
}

/// A very long path (60 KB, under the http crate URI cap) on the UI side is a plain 404 with the header set.
#[tokio::test]
async fn very_long_paths_are_404() {
    let (app, _) = app(false);
    let long_seg = "a".repeat(65);
    let huge = format!("/live/{}", "a".repeat(60_000));
    for p in [
        format!("/live/{long_seg}"),
        format!("/assets/{}", "a".repeat(60_000)),
        huge,
        format!("/{}", "live/".repeat(5_000)),
    ] {
        let (status, h, _) = send(&app, Method::GET, &p, &[("host", "x.invalid")]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "len {}", p.len());
        assert_header_set(&h, "long", true);
    }
    // Exactly 64 bytes is still a client route.
    let ok = format!("/live/{}/{}", "a".repeat(64), "b".repeat(64));
    let (status, _, body) = send(&app, Method::GET, &ok, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], INDEX);
}

/// The 405 on a UI path keeps `Allow` after the JSON error mapping.
#[tokio::test]
async fn ui_405_keeps_allow_and_no_store() {
    let (app, _) = app(false);
    let asset = format!("/assets/{}", js_name());
    for p in ["/", "/settings/x", asset.as_str()] {
        let (status, h, _) = send(&app, Method::POST, p, &[]).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{p}");
        assert_eq!(h.get_all("allow").iter().count(), 1, "{p}");
        assert_eq!(h.get("allow").unwrap(), "GET, HEAD", "{p}");
        assert_eq!(h.get("cache-control").unwrap(), "no-store", "{p}");
    }
}

// ---- UiAssets boundaries -------------------------------------------------------------

fn index_only_manifest_padded(total: usize) -> Vec<u8> {
    let mut m = manifest(&[index_entry()]);
    let pad = total - m.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&m[..m.len() - 1]);
    out.extend(std::iter::repeat_n(b' ', pad));
    out.push(*m.last().unwrap());
    m.clear();
    out
}

#[test]
fn manifest_cap_is_exact() {
    let at = index_only_manifest_padded(MAX_MANIFEST_BYTES);
    assert_eq!(at.len(), MAX_MANIFEST_BYTES);
    assert!(UiAssets::new(&at, vec![index_file()]).is_ok());
    let over = index_only_manifest_padded(MAX_MANIFEST_BYTES + 1);
    assert!(matches!(
        UiAssets::new(&over, vec![index_file()]),
        Err(UiAssetsError::ManifestTooLarge { .. })
    ));
}

#[test]
fn duplicate_json_fields_are_refused() {
    let e = index_entry().to_string();
    let cases = [
        format!(
            r#"{{"schema":1,"schema":1,"index":"index.html","openapi_sha256":"{OPENAPI}","files":[{e}]}}"#
        ),
        format!(
            r#"{{"schema":1,"index":"index.html","index":"index.html","openapi_sha256":"{OPENAPI}","files":[{e}]}}"#
        ),
        format!(
            r#"{{"schema":1,"index":"index.html","openapi_sha256":"{OPENAPI}","files":[{{"name":"index.html","name":"index.html","size":{},"sha256":"{}"}}]}}"#,
            INDEX.len(),
            hex(INDEX)
        ),
    ];
    for m in cases {
        assert!(
            matches!(
                UiAssets::new(m.as_bytes(), vec![index_file()]),
                Err(UiAssetsError::ManifestInvalid(_))
            ),
            "{m}"
        );
    }
}

#[test]
fn hostile_manifest_values_are_refused() {
    let good = index_entry();
    let mutate = |f: &dyn Fn(&mut Value)| {
        let mut v = json!({
            "schema": 1, "index": "index.html", "openapi_sha256": OPENAPI, "files": [good.clone()]
        });
        f(&mut v);
        serde_json::to_vec(&v).unwrap()
    };
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "negative size",
            mutate(&|v| v["files"][0]["size"] = json!(-1)),
        ),
        (
            "float size",
            mutate(&|v| v["files"][0]["size"] = json!(1.5)),
        ),
        (
            "u64 max size",
            mutate(&|v| v["files"][0]["size"] = json!(u64::MAX)),
        ),
        ("schema 2", mutate(&|v| v["schema"] = json!(2))),
        ("schema string", mutate(&|v| v["schema"] = json!("1"))),
        ("index other", mutate(&|v| v["index"] = json!("INDEX.HTML"))),
        (
            "index path",
            mutate(&|v| v["index"] = json!("./index.html")),
        ),
        (
            "upper digest",
            mutate(&|v| v["openapi_sha256"] = json!(OPENAPI.replace('0', "A"))),
        ),
        (
            "short digest",
            mutate(&|v| v["openapi_sha256"] = json!("00")),
        ),
        ("extra top field", mutate(&|v| v["extra"] = json!(1))),
        (
            "extra entry field",
            mutate(&|v| v["files"][0]["type"] = json!("text/html")),
        ),
        ("no files", mutate(&|v| v["files"] = json!([]))),
        ("files null", mutate(&|v| v["files"] = json!(null))),
    ];
    for (what, m) in cases {
        assert!(UiAssets::new(&m, vec![index_file()]).is_err(), "{what}");
    }
    // A non-UTF-8 and a BOM-prefixed manifest are refused, not panicked on.
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend(manifest(std::slice::from_ref(&good)));
    assert!(UiAssets::new(&bom, vec![index_file()]).is_err());
    assert!(UiAssets::new(&[0xff, 0xfe, 0x00], vec![index_file()]).is_err());
    assert!(UiAssets::new(b"", vec![index_file()]).is_err());
}

#[test]
fn hostile_names_are_refused() {
    let sha = hex(JS);
    let h = &sha[..16];
    let names = [
        format!("../adv-{h}.js"),
        format!("a/adv-{h}.js"),
        format!("adv-{h}.js\0"),
        format!("ADV-{h}.js"),
        format!("adv-{}.js", h.to_uppercase()),
        format!("adv-{h}.JS"),
        format!("adv-{h}.js.gz"),
        format!("adv-{h}.html"),
        format!("adv-{h}.map"),
        format!("a-b-{h}.js"),
        format!("-{h}.js"),
        format!("adv{h}.js"),
        format!("adv-{h}"),
        format!("adv-{h}."),
        format!(".adv-{h}.js"),
        format!("adv-{h}0.js"),
        format!("adv-{}.js", &h[..15]),
        format!("\u{0430}dv-{h}.js"), // Cyrillic a
        format!("adv -{h}.js"),
        format!("adv-{h}.js "),
        format!("adv%2d{h}.js"),
        "index.htm".to_owned(),
        format!("{}-{h}.js", "a".repeat(80)), // 80 + 1 + 16 + 3 = 100 > 96
    ];
    for name in names {
        let m = manifest(&[
            index_entry(),
            json!({"name": name, "size": JS.len(), "sha256": sha}),
        ]);
        let files = vec![
            index_file(),
            UiFile {
                name: name.clone(),
                raw: Bytes::from_static(JS),
                gzip: None,
            },
        ];
        assert!(UiAssets::new(&m, files).is_err(), "{name:?}");
    }
    // 96 bytes exactly is accepted.
    let name = format!("{}-{h}.js", "a".repeat(76));
    assert_eq!(name.len(), 96);
    let m = manifest(&[
        index_entry(),
        json!({"name": name, "size": JS.len(), "sha256": sha}),
    ]);
    let files = vec![
        index_file(),
        UiFile {
            name,
            raw: Bytes::from_static(JS),
            gzip: None,
        },
    ];
    assert!(UiAssets::new(&m, files).is_ok());
}

/// Exactly 64 entries are accepted (sizes and hashes real), 65 refused before any file is
/// looked at.
#[test]
fn entry_cap_is_exact() {
    let mut entries = vec![index_entry()];
    let mut files = vec![index_file()];
    let mut datas: Vec<Vec<u8>> = Vec::new();
    for i in 0..MAX_ENTRIES - 1 {
        datas.push(format!("data {i}").into_bytes());
    }
    for (i, d) in datas.iter().enumerate() {
        let name = format!("f{i}-{}.css", &hex(d)[..16]);
        entries.push(json!({"name": name, "size": d.len(), "sha256": hex(d)}));
        files.push(UiFile {
            name,
            raw: Bytes::from(d.clone()),
            gzip: None,
        });
    }
    assert_eq!(entries.len(), MAX_ENTRIES);
    assert!(UiAssets::new(&manifest(&entries), files.clone()).is_ok());
    let d = b"one more".to_vec();
    entries.push(
        json!({"name": format!("g-{}.css", &hex(&d)[..16]), "size": d.len(), "sha256": hex(&d)}),
    );
    assert!(matches!(
        UiAssets::new(&manifest(&entries), files),
        Err(UiAssetsError::TooManyFiles { count: 65 })
    ));
}

/// A file of exactly 8 MiB is accepted; the cap is on the manifest size, so an 8 MiB + 1
/// claim is refused even when the caller supplies nothing.
#[test]
fn per_file_cap_is_exact() {
    let big = vec![b'a'; usize::try_from(MAX_FILE_BYTES).unwrap()];
    let sha = hex(&big);
    let name = format!("big-{}.js", &sha[..16]);
    let m = manifest(&[
        index_entry(),
        json!({"name": name, "size": big.len(), "sha256": sha}),
    ]);
    let files = vec![
        index_file(),
        UiFile {
            name: name.clone(),
            raw: Bytes::from(big),
            gzip: None,
        },
    ];
    assert!(UiAssets::new(&m, files).is_ok());
    let m = manifest(&[
        index_entry(),
        json!({"name": name, "size": MAX_FILE_BYTES + 1, "sha256": sha}),
    ]);
    assert!(matches!(
        UiAssets::new(&m, vec![]),
        Err(UiAssetsError::FileTooLarge { .. })
    ));
}

/// A served index with a gzip variant on a client route negotiates like an asset.
#[tokio::test]
async fn client_route_index_negotiates_gzip() {
    let (app, _) = app(false);
    let (_, h, body) = send(
        &app,
        Method::GET,
        "/archive/cam/2026-11-29T10:00:00+02:00",
        &[("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(&body[..], INDEX_GZ);
    assert_eq!(h.get("content-encoding").unwrap(), "gzip");
    assert_eq!(h.get("vary").unwrap(), "Accept-Encoding");
    assert_eq!(h.get("cache-control").unwrap(), "no-store");
    let (_, h, body) = send(&app, Method::GET, "/archive", &[]).await;
    assert_eq!(&body[..], INDEX);
    assert!(h.get("content-encoding").is_none());
    assert_eq!(h.get("vary").unwrap(), "Accept-Encoding");
}

// ---- On the wire (a loopback socket on an ephemeral port) ------------------------------

/// Sends `raw` over a real socket to `app` served by hyper and returns the raw response
/// head and body bytes as text (lossy). The read timeout is only a hang guard.
async fn wire(app: Router, raw: Vec<u8>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    let out = tokio::task::spawn_blocking(move || {
        use std::io::{Read as _, Write as _};
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        s.write_all(&raw).unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            match s.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
    .await
    .unwrap();
    server.abort();
    out
}

fn head_value<'a>(resp: &'a str, name: &str) -> Option<&'a str> {
    let head = resp.split("\r\n\r\n").next().unwrap_or("");
    head.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

#[tokio::test]
async fn head_content_length_survives_hyper() {
    let (app, _) = app(false);
    let path = format!("/assets/{}", js_name());
    for (ae, want) in [("identity", JS.len()), ("gzip", JS_GZ.len())] {
        let req = format!(
            "HEAD {path} HTTP/1.1\r\nHost: nvr.example.invalid\r\nAccept-Encoding: {ae}\r\nConnection: close\r\n\r\n"
        );
        let resp = wire(app.clone(), req.into_bytes()).await;
        assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
        assert_eq!(
            head_value(&resp, "content-length"),
            Some(want.to_string().as_str()),
            "{ae}: {resp}"
        );
        assert_eq!(head_value(&resp, "content-security-policy"), Some(CSP));
        assert_eq!(head_value(&resp, "x-content-type-options"), Some("nosniff"));
    }
    let req = "HEAD / HTTP/1.1\r\nHost: nvr.example.invalid\r\nConnection: close\r\n\r\n";
    let resp = wire(app.clone(), req.as_bytes().to_vec()).await;
    assert_eq!(
        head_value(&resp, "content-length"),
        Some(INDEX.len().to_string().as_str()),
        "{resp}"
    );
}

/// ADR 0010 section 5: a request hyper refuses before the router sees it carries none of the
/// header set (the stated boundary); a well-formed one on the same server carries it.
#[tokio::test]
async fn malformed_request_boundary_on_the_wire() {
    let (app, _) = app(false);
    let resp = wire(
        app.clone(),
        b"GET / HTTP/1.1\r\nHost: x\r\nBad Header\r\n\r\n".to_vec(),
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 400"), "{resp}");
    assert_eq!(head_value(&resp, "content-security-policy"), None);
    let resp = wire(
        app,
        b"GET /live HTTP/1.1\r\nHost: x.invalid\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert_eq!(head_value(&resp, "content-security-policy"), Some(CSP));
    assert_eq!(
        head_value(&resp, "strict-transport-security"),
        Some("max-age=86400")
    );
}

/// HTTP/1.1 absolute-form: the request target's authority overrides Host (RFC 9112 3.2.2),
/// so a remote absolute-form target with a spoofed local Host still gets HSTS.
#[tokio::test]
async fn absolute_form_authority_wins_over_host_for_hsts() {
    let (app, _) = app(false);
    let resp = wire(
        app,
        b"GET http://nvr.example.invalid/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            .to_vec(),
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert_eq!(
        head_value(&resp, "strict-transport-security"),
        Some("max-age=86400"),
        "{resp}"
    );
}
