//! Adversary tests for #288, round 2: wire-level request-target forms, the auth boundary
//! through absolute-form targets, gzip negotiation edges and method handling on UI paths.
#![expect(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{UiAssets, UiFile, router_with_ui};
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

fn status_line(resp: &str) -> &str {
    resp.lines().next().unwrap_or("")
}

/// Absolute-form request targets reach the dispatcher with the URI path only: an `/api/`
/// path stays behind auth whatever the authority, and a non-`/api/` path is never an API
/// body.
#[tokio::test]
async fn absolute_form_targets_keep_the_auth_boundary() {
    let (app, _) = app(false);
    for target in [
        "http://localhost/api/v1/cameras",
        "http://nvr.example.invalid/api/v1/cameras",
        "https://127.0.0.1:443/api/v1/cameras",
        "http://[::1]/api/v1/openapi.json",
        "http://nvr.example.invalid/api/../api/v1/cameras",
    ] {
        let req = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let resp = wire(app.clone(), req.into_bytes()).await;
        assert!(
            resp.starts_with("HTTP/1.1 401"),
            "{target}: {}",
            status_line(&resp)
        );
        assert_eq!(
            head_value(&resp, "cache-control"),
            Some("no-store"),
            "{target}"
        );
        assert_eq!(head_value(&resp, "content-security-policy"), Some(CSP));
    }
    for target in [
        "http://nvr.example.invalid//api/v1/cameras",
        "http://nvr.example.invalid/API/v1/cameras",
        "http://nvr.example.invalid/api",
    ] {
        let req = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let resp = wire(app.clone(), req.into_bytes()).await;
        assert!(
            resp.starts_with("HTTP/1.1 404"),
            "{target}: {}",
            status_line(&resp)
        );
        assert!(!resp.contains("\"id\""), "{target}: {resp}");
    }
}

/// Non-origin request-target forms (`OPTIONS *`, `CONNECT host:port`) never get a UI file or
/// an API body; when the router answers, the header set is on the response.
#[tokio::test]
async fn asterisk_and_authority_forms_are_never_served() {
    let (app, _) = app(false);
    for raw in [
        "OPTIONS * HTTP/1.1\r\nHost: nvr.example.invalid\r\nConnection: close\r\n\r\n",
        "CONNECT nvr.example.invalid:443 HTTP/1.1\r\nHost: nvr.example.invalid:443\r\nConnection: close\r\n\r\n",
    ] {
        let resp = wire(app.clone(), raw.as_bytes().to_vec()).await;
        let line = status_line(&resp).to_owned();
        assert!(!line.contains(" 200"), "{raw:?}: {line}");
        assert!(!resp.contains("<!doctype html>"), "{raw:?}: {resp}");
        if !resp.is_empty() && head_value(&resp, "content-length") != Some("0")
            || line.contains(" 404")
            || line.contains(" 405")
        {
            assert_eq!(
                head_value(&resp, "content-security-policy"),
                Some(CSP),
                "{raw:?}: {resp}"
            );
        }
    }
}

/// Every method other than GET and HEAD on an existing UI path is `405` with `Allow`; on an
/// unknown path it is `404` whatever the method.
#[tokio::test]
async fn unusual_methods_on_ui_paths() {
    let (app, _) = app(false);
    let asset = format!("/assets/{}", js_name());
    let methods = [
        Method::POST,
        Method::PUT,
        Method::DELETE,
        Method::PATCH,
        Method::OPTIONS,
        Method::TRACE,
        Method::from_bytes(b"PROPFIND").unwrap(),
        Method::from_bytes(b"get").unwrap(),
    ];
    for m in &methods {
        for p in ["/", "/live", "/archive/a/b", asset.as_str()] {
            let (status, h, body) = send(&app, m.clone(), p, &[]).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{m} {p}");
            assert_eq!(h.get("allow").unwrap(), "GET, HEAD", "{m} {p}");
            assert_eq!(h.get("cache-control").unwrap(), "no-store", "{m} {p}");
            assert_ne!(&body[..], INDEX, "{m} {p}");
            assert_header_set(&h, "405", true);
        }
        for p in ["/nope", "/assets/nope-0000000000000000.js", "/live/"] {
            let (status, h, _) = send(&app, m.clone(), p, &[]).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{m} {p}");
            assert_eq!(h.get("cache-control").unwrap(), "no-store", "{m} {p}");
        }
    }
}

/// `Accept-Encoding` edge cases through the router, including a list split over header
/// lines and explicit refusals that must beat `*`.
#[tokio::test]
async fn gzip_negotiation_edges_through_the_router() {
    let (app, _) = app(false);
    let asset = format!("/assets/{}", js_name());
    let cases: &[(&[&str], bool)] = &[
        (&["gzip;q=0", "*"], false),
        (&["*", "gzip;q=0"], false),
        (&["*;q=0"], false),
        (&["identity"], false),
        (&[""], false),
        (&["GZip"], true),
        (&["x-gzip;q=0.001"], true),
        (&["gzip;q=0.000"], false),
        (&["gzip;q=1.0001"], false),
        (&["gzip;q=-1"], false),
        (&["gzip ; q = 0.5"], true),
        (&["br, deflate"], false),
        (&["br", "gzip"], true),
        (&["gzip;q=0, x-gzip;q=0"], false),
    ];
    for (values, want_gz) in cases {
        let headers: Vec<(&str, &str)> = values.iter().map(|v| ("accept-encoding", *v)).collect();
        let (status, h, body) = send(&app, Method::GET, &asset, &headers).await;
        assert_eq!(status, StatusCode::OK, "{values:?}");
        assert_eq!(h.get("vary").unwrap(), "Accept-Encoding", "{values:?}");
        let cl: usize = h
            .get("content-length")
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(cl, body.len(), "{values:?}: content-length matches body");
        if *want_gz {
            assert_eq!(&body[..], JS_GZ, "{values:?}");
            assert_eq!(h.get("content-encoding").unwrap(), "gzip", "{values:?}");
        } else {
            assert_eq!(&body[..], JS, "{values:?}");
            assert!(h.get("content-encoding").is_none(), "{values:?}");
        }
        assert_eq!(
            h.get("content-type").unwrap(),
            "text/javascript; charset=utf-8",
            "{values:?}"
        );
    }
}

/// HSTS and the local-host heuristic on the wire: IPv6 and port forms, an HTTP/1.0 request
/// with no Host, and a lower-case/upper-case authority.
#[tokio::test]
async fn hsts_on_the_wire_for_host_forms() {
    let (app, _) = app(false);
    let cases: &[(&str, bool)] = &[
        (
            "GET / HTTP/1.1\r\nHost: [::1]:8080\r\nConnection: close\r\n\r\n",
            false,
        ),
        (
            "GET / HTTP/1.1\r\nHost: LOCALHOST.\r\nConnection: close\r\n\r\n",
            false,
        ),
        (
            "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            false,
        ),
        (
            "GET / HTTP/1.1\r\nHost: [2001:db8::1]:443\r\nConnection: close\r\n\r\n",
            true,
        ),
        ("GET / HTTP/1.0\r\n\r\n", true),
        (
            "GET http://[::1]:9/ HTTP/1.1\r\nHost: nvr.example.invalid\r\nConnection: close\r\n\r\n",
            false,
        ),
        (
            "GET http://a.localhost/live HTTP/1.1\r\nHost: nvr.example.invalid\r\nConnection: close\r\n\r\n",
            false,
        ),
    ];
    for (raw, want) in cases {
        let resp = wire(app.clone(), raw.as_bytes().to_vec()).await;
        assert!(resp.starts_with("HTTP/1."), "{raw:?}: {resp}");
        let got = head_value(&resp, "strict-transport-security");
        if *want {
            assert_eq!(got, Some("max-age=86400"), "{raw:?}: {resp}");
        } else {
            assert_eq!(got, None, "{raw:?}: {resp}");
        }
        assert_eq!(
            head_value(&resp, "content-security-policy"),
            Some(CSP),
            "{raw:?}"
        );
    }
}

/// A query never changes the entry and a hashed asset name never matches with extra
/// characters, case changes or the index name.
#[tokio::test]
async fn asset_lookup_is_exact() {
    let (app, _) = app(false);
    let name = js_name();
    let (status, _, body) = send(
        &app,
        Method::GET,
        &format!("/assets/{name}?v=1&x=/../"),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], JS);
    let upper = name.to_ascii_uppercase();
    let encoded = name.replace('-', "%2D");
    for p in [
        format!("/assets/{name}/"),
        format!("/assets/{name}."),
        format!("/assets/{name}.gz"),
        format!("/assets/{upper}"),
        format!("/assets/{encoded}"),
        format!("/assets//{name}"),
        format!("/assets/./{name}"),
        format!("/assets/x/../{name}"),
        format!("/ASSETS/{name}"),
        format!("/{name}"),
        format!("/assets/{name};"),
        "/assets/index.html".to_owned(),
        "/assets/".to_owned(),
        "/assets".to_owned(),
        "/index.html".to_owned(),
        "/manifest.json".to_owned(),
        "/assets/manifest.json".to_owned(),
    ] {
        let (status, h, body) = send(&app, Method::GET, &p, &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{p}");
        assert_ne!(&body[..], JS, "{p}");
        assert_ne!(&body[..], INDEX, "{p}");
        assert_eq!(h.get("cache-control").unwrap(), "no-store", "{p}");
    }
}
