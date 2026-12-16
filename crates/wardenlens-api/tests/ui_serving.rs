//! Serving the UI bundle through the public router (#288, ADR 0010 section 5): routing, the
//! header set on every route, cache headers and content negotiation.
#![expect(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{UiAssets, UiFile, router, router_with_ui};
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

struct NoDir;

impl CameraDirectory for NoDir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(Vec::new()))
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

/// One synthetic bundle entry: (served name, content type, raw bytes, gzip bytes).
struct Item {
    name: String,
    content_type: &'static str,
    raw: &'static [u8],
    gzip: Option<&'static [u8]>,
}

fn items() -> Vec<Item> {
    let mk = |stem: &str, ext: &str, ct, raw: &'static [u8], gzip| Item {
        name: format!("{stem}-{}.{ext}", &hex(raw)[..16]),
        content_type: ct,
        raw,
        gzip,
    };
    vec![
        mk(
            "app",
            "js",
            "text/javascript; charset=utf-8",
            b"export {};",
            Some(b"JSGZ"),
        ),
        mk(
            "app_bg",
            "wasm",
            "application/wasm",
            b"\0asm\x01\0\0\0",
            None,
        ),
        mk(
            "style",
            "css",
            "text/css; charset=utf-8",
            b"body{}",
            Some(b"CSSGZ"),
        ),
        mk("logo", "svg", "image/svg+xml", b"<svg/>", None),
        mk("logo", "png", "image/png", b"\x89PNG", None),
        mk("fav", "ico", "image/vnd.microsoft.icon", b"ICO", None),
        mk("font", "woff2", "font/woff2", b"wOF2", None),
    ]
}

const INDEX: &[u8] = b"<!doctype html><title>wl</title>";
const INDEX_GZ: &[u8] = b"IDXGZ";

fn bundle() -> (UiAssets, Vec<Item>) {
    let items = items();
    let mut entries = vec![serde_json::json!({
        "name": "index.html", "size": INDEX.len(), "sha256": hex(INDEX),
        "gzip": {"size": INDEX_GZ.len(), "sha256": hex(INDEX_GZ)}
    })];
    let mut files = vec![UiFile {
        name: "index.html".to_owned(),
        raw: Bytes::from_static(INDEX),
        gzip: Some(Bytes::from_static(INDEX_GZ)),
    }];
    for it in &items {
        let mut e =
            serde_json::json!({"name": it.name, "size": it.raw.len(), "sha256": hex(it.raw)});
        if let Some(gz) = it.gzip {
            e["gzip"] = serde_json::json!({"size": gz.len(), "sha256": hex(gz)});
        }
        entries.push(e);
        files.push(UiFile {
            name: it.name.clone(),
            raw: Bytes::from_static(it.raw),
            gzip: it.gzip.map(Bytes::from_static),
        });
    }
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schema": 1, "index": "index.html", "openapi_sha256": hex(b"api"), "files": entries
    }))
    .unwrap();
    (UiAssets::new(&manifest, files).unwrap(), items)
}

fn store() -> (Arc<Store>, String) {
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
    (Arc::new(store), format!("Bearer {}", token.expose()))
}

fn app_ui() -> (Router, String, Vec<Item>) {
    let (store, auth) = store();
    let (ui, items) = bundle();
    let app = router_with_ui(
        store,
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
        ui,
    );
    (app, auth, items)
}

fn app_no_ui() -> (Router, String) {
    let (store, auth) = store();
    let app = router(
        store,
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
    );
    (app, auth)
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Bytes) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "nvr.example.invalid");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp: Response<Body> = app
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

async fn get(app: &Router, path: &str) -> (StatusCode, HeaderMap, Bytes) {
    send(app, Method::GET, path, &[]).await
}

fn header_str<'a>(h: &'a HeaderMap, name: &str) -> &'a str {
    h.get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("<absent>")
}

const CSP: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob: data:; media-src blob:; connect-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// The ADR 0010 section 5 header set, asserted verbatim.
fn assert_header_set(h: &HeaderMap, what: &str) {
    let expect = [
        ("content-security-policy", CSP),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        ("strict-transport-security", "max-age=86400"),
    ];
    for (name, value) in expect {
        let all: Vec<_> = h.get_all(name).iter().collect();
        assert_eq!(all.len(), 1, "{what}: exactly one {name}");
        assert_eq!(header_str(h, name), value, "{what}: {name}");
    }
}

#[tokio::test]
async fn every_manifest_entry_is_served_with_its_content_type() {
    let (app, _auth, items) = app_ui();
    for it in &items {
        let (status, h, body) = get(&app, &format!("/assets/{}", it.name)).await;
        assert_eq!(status, StatusCode::OK, "{}", it.name);
        assert_eq!(
            header_str(&h, "content-type"),
            it.content_type,
            "{}",
            it.name
        );
        assert_eq!(&body[..], it.raw, "{}", it.name);
        assert_eq!(header_str(&h, "content-length"), it.raw.len().to_string());
        assert!(h.get("content-encoding").is_none());
        assert_eq!(h.contains_key("vary"), it.gzip.is_some(), "{}", it.name);
    }
    let (status, h, body) = get(&app, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_str(&h, "content-type"), "text/html; charset=utf-8");
    assert_eq!(&body[..], INDEX);
}

#[tokio::test]
async fn cache_headers() {
    let (app, _auth, items) = app_ui();
    for it in &items {
        let (_, h, _) = get(&app, &format!("/assets/{}", it.name)).await;
        assert_eq!(
            header_str(&h, "cache-control"),
            "public, max-age=31536000, immutable",
            "{}",
            it.name
        );
    }
    for path in [
        "/",
        "/live",
        "/archive/cam-1/2026-11-29T10:00:00+02:00",
        "/login?next=/live",
    ] {
        let (status, h, body) = get(&app, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(header_str(&h, "cache-control"), "no-store", "{path}");
        assert_eq!(&body[..], INDEX, "{path}");
    }
}

#[tokio::test]
async fn paths_outside_the_manifest_and_pass_list_are_404() {
    let (app, _auth, items) = app_ui();
    let asset = format!("/assets/{}", items[0].name);
    let table: Vec<String> = [
        "/assets/index.html",
        "/index.html",
        "/assets/",
        "/assets",
        "/assets/nope-0123456789abcdef.js",
        "/assets/../index.html",
        "/assets/%2e%2e/index.html",
        "/assets/%2E%2E%2Findex.html",
        "/assets/sub%2fapp.js",
        "/assets/%00",
        "/assets/%5capp.js",
        "/%2e%2e/etc/passwd",
        "/../x",
        "/./live",
        "/live/",
        "/live//a",
        "/live/a/",
        "/live/a/b/c",
        "/live/..",
        "/live/.",
        "/live/a/..",
        "/live/%2e%2e",
        "/live/a%2fb",
        "/live/a%2Fb",
        "/live/a%00",
        "/live/a%5cb",
        "/live/%",
        "/live/a%20b",
        "/LIVE",
        "/nope",
        "/nope/x",
        "/api",
        "/apix",
        "/API/v1/health",
        "//",
        "//live",
        "/%00",
        "/live%00",
        "/live%2fx",
        "/.hidden",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain([
        format!("{asset}/"),
        format!("{asset}%00"),
        asset.to_uppercase(),
    ])
    .collect();
    for path in &table {
        for method in [Method::GET, Method::HEAD, Method::POST, Method::DELETE] {
            let (status, h, _) = send(&app, method.clone(), path, &[]).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_eq!(header_str(&h, "cache-control"), "no-store", "{path}");
            assert_header_set(&h, path);
        }
    }
}

#[tokio::test]
async fn pass_listed_routes_are_the_index_and_the_query_is_ignored() {
    let (app, _auth, items) = app_ui();
    for path in [
        "/",
        "/archive",
        "/cameras",
        "/live",
        "/login",
        "/recent",
        "/settings",
        "/cameras/cam-1",
        "/archive/cam-1/2026-11-29T10:00:00+02:00",
        "/recent/a_b.c~d:e+f",
        "/?x=1",
        "/login?next=/live",
        "/live?a=%00&b=../x",
    ] {
        let (status, _, body) = get(&app, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(&body[..], INDEX, "{path}");
    }
    let (status, _, body) = get(&app, &format!("/assets/{}?v=1", items[0].name)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], items[0].raw);
    // A query never makes a non-route a route.
    let (status, ..) = get(&app, "/nope?x=/live").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn methods_on_ui_paths() {
    let (app, _auth, items) = app_ui();
    let asset = format!("/assets/{}", items[0].name);
    for path in ["/", "/live", "/cameras/cam-1", asset.as_str()] {
        for method in [
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::OPTIONS,
        ] {
            let (status, h, _) = send(&app, method.clone(), path, &[]).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
            assert_eq!(header_str(&h, "allow"), "GET, HEAD", "{method} {path}");
            assert_eq!(header_str(&h, "cache-control"), "no-store");
            assert_header_set(&h, path);
        }
        let (status, h, body) = send(&app, Method::HEAD, path, &[]).await;
        assert_eq!(status, StatusCode::OK, "HEAD {path}");
        assert!(body.is_empty());
        assert!(h.contains_key("content-length"));
    }
}

#[tokio::test]
async fn gzip_is_served_to_clients_that_accept_it() {
    let (app, _auth, items) = app_ui();
    let js = &items[0];
    let path = format!("/assets/{}", js.name);
    let cases: &[(&[(&str, &str)], bool)] = &[
        (&[], false),
        (&[("accept-encoding", "gzip")], true),
        (&[("accept-encoding", "GZip")], true),
        (&[("accept-encoding", "x-gzip")], true),
        (&[("accept-encoding", "*")], true),
        (&[("accept-encoding", "br, deflate")], false),
        (&[("accept-encoding", "gzip;q=0")], false),
        (&[("accept-encoding", "gzip;q=0, *")], false),
    ];
    for (headers, gz) in cases {
        let (status, h, body) = send(&app, Method::GET, &path, headers).await;
        assert_eq!(status, StatusCode::OK);
        let want = if *gz { js.gzip.unwrap() } else { js.raw };
        assert_eq!(&body[..], want, "{headers:?}");
        assert_eq!(h.get("content-encoding").is_some(), *gz, "{headers:?}");
        assert_eq!(header_str(&h, "content-length"), want.len().to_string());
        assert_eq!(header_str(&h, "vary"), "Accept-Encoding");
        assert_eq!(header_str(&h, "content-type"), js.content_type);
    }
    // The index has a variant too; a wasm (no variant) never gets Content-Encoding.
    let (_, h, body) = send(&app, Method::GET, "/", &[("accept-encoding", "gzip")]).await;
    assert_eq!(&body[..], INDEX_GZ);
    assert_eq!(header_str(&h, "content-encoding"), "gzip");
    let wasm = format!("/assets/{}", items[1].name);
    let (_, h, _) = send(&app, Method::GET, &wasm, &[("accept-encoding", "gzip")]).await;
    assert!(h.get("content-encoding").is_none());
    assert!(h.get("vary").is_none());
}

#[tokio::test]
async fn api_routes_keep_requiring_auth_and_ui_paths_never_do() {
    let (app, auth, _items) = app_ui();
    let (status, ..) = get(&app, "/api/v1/cameras").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = get(&app, "/api/v1/nope").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = send(
        &app,
        Method::GET,
        "/api/v1/nope",
        &[("authorization", &auth)],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, body) = get(&app, "/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], br#"{"status":"ok","remote":"unknown"}"#);
    let (status, ..) = send(
        &app,
        Method::GET,
        "/api/v1/cameras",
        &[("authorization", &auth)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // A bad token on a UI path is ignored: the UI is public.
    let (status, ..) = send(
        &app,
        Method::GET,
        "/",
        &[("authorization", "Bearer nonsense")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

/// Every route of the router, taken from the served `OpenAPI` document (so a route added
/// later is covered without editing this test), plus the UI paths and unknown paths.
async fn route_table(app: &Router, auth: &str, items: &[Item]) -> Vec<(Method, String)> {
    let (status, _, body) = send(
        app,
        Method::GET,
        "/api/v1/openapi.json",
        &[("authorization", auth)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let doc: Value = serde_json::from_slice(&body).unwrap();
    let mut table = Vec::new();
    for (path, ops) in doc["paths"].as_object().unwrap() {
        let concrete = path.replace("{camera_id}", "cam1").replace("{id}", "x");
        let concrete = concrete
            .split('/')
            .map(|s| if s.starts_with('{') { "p1" } else { s })
            .collect::<Vec<_>>()
            .join("/");
        for m in ops.as_object().unwrap().keys() {
            table.push((
                Method::from_bytes(m.to_uppercase().as_bytes()).unwrap(),
                concrete.clone(),
            ));
        }
    }
    assert!(
        table.len() >= 6,
        "the document lists the API routes: {table:?}"
    );
    assert!(table.iter().any(|(_, p)| p == "/api/v1/health"));
    assert!(table.iter().any(|(_, p)| p.starts_with("/api/v1/cameras")));
    assert!(table.iter().any(|(_, p)| p.contains("recordings")));
    let mut ui = vec![
        "/".to_owned(),
        "/live".to_owned(),
        "/cameras/c1".to_owned(),
        "/nope".to_owned(),
        "/api/v1/unknown".to_owned(),
        "/api".to_owned(),
        "/assets/nope".to_owned(),
    ];
    ui.extend(items.iter().map(|i| format!("/assets/{}", i.name)));
    for p in ui {
        table.push((Method::GET, p));
    }
    table
}

#[tokio::test]
async fn every_route_carries_the_header_set() {
    for with_ui in [true, false] {
        let (app, auth, items) = if with_ui {
            app_ui()
        } else {
            let (app, auth) = app_no_ui();
            (app, auth, items())
        };
        let table = route_table(&app, &auth, &items).await;
        let mut checked = 0;
        for (method, path) in &table {
            // Each route as a bare caller, as an authenticated caller, with a wrong method and
            // as an oversize request.
            for method in [method.clone(), Method::DELETE, Method::HEAD, Method::PUT] {
                for creds in [None, Some(auth.as_str()), Some("Bearer nonsense")] {
                    let headers: Vec<(&str, &str)> =
                        creds.map(|c| ("authorization", c)).into_iter().collect();
                    let (status, h, _) = send(&app, method.clone(), path, &headers).await;
                    let what = format!("ui={with_ui} {method} {path} ({status})");
                    assert_header_set(&h, &what);
                    if path.starts_with("/api/") {
                        assert_eq!(header_str(&h, "cache-control"), "no-store", "{what}");
                    }
                    checked += 1;
                }
            }
        }
        assert!(checked >= table.len() * 12);
        // 413: the body limit answers before any handler.
        let big = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/health")
            .header(header::HOST, "nvr.example.invalid")
            .header(header::CONTENT_LENGTH, "1000000")
            .body(Body::from(vec![0_u8; 1_000_000]))
            .unwrap();
        let resp = app.clone().oneshot(big).await.unwrap();
        assert_header_set(resp.headers(), "oversize body");
        assert_eq!(header_str(resp.headers(), "cache-control"), "no-store");
    }
}

#[tokio::test]
async fn no_ui_means_404_everywhere_outside_api() {
    let (app, _auth) = app_no_ui();
    for path in [
        "/",
        "/live",
        "/login",
        "/index.html",
        "/assets/app-0123456789abcdef.js",
        "/nope",
        "/api",
    ] {
        for method in [Method::GET, Method::HEAD, Method::POST] {
            let (status, h, _) = send(&app, method.clone(), path, &[]).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_eq!(header_str(&h, "cache-control"), "no-store", "{path}");
            assert_header_set(&h, path);
        }
    }
    let (status, ..) = get(&app, "/api/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = get(&app, "/api/v1/cameras").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn hsts_is_not_sent_for_local_hosts() {
    let (app, _auth, _items) = app_ui();
    for host in [
        "localhost",
        "localhost:8080",
        "127.0.0.1:8080",
        "[::1]:8080",
        "a.localhost",
        "LOCALHOST.",
    ] {
        for path in ["/", "/api/v1/health", "/nope"] {
            let (_, h, _) = send_host(&app, path, host).await;
            assert!(
                h.get("strict-transport-security").is_none(),
                "{host} {path}"
            );
            // Everything else stays.
            assert_eq!(header_str(&h, "content-security-policy"), CSP);
        }
    }
    let (_, h, _) = send_host(&app, "/", "nvr.example.invalid:8443").await;
    assert_eq!(header_str(&h, "strict-transport-security"), "max-age=86400");
}

async fn send_host(app: &Router, path: &str, host: &str) -> (StatusCode, HeaderMap, Bytes) {
    let req = Request::builder()
        .uri(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = resp.into_parts();
    (
        parts.status,
        parts.headers,
        body.collect().await.unwrap().to_bytes(),
    )
}
