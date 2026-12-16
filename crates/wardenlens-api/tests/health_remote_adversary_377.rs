//! Adversarial tests of the `remote` field of the health body (#377, ADR 0015 section 10),
//! through the public router only.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use wardenlens_api::{router, with_remote_status};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::remote::{MemoryRemoteStatus, RemoteState, RemoteStatus};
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

fn bare() -> Router {
    router(
        Arc::new(Store::default()),
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
    )
}

/// Literal bodies (TEST-8).
const BODIES: [(RemoteState, &str); 5] = [
    (
        RemoteState::NotConfigured,
        r#"{"status":"ok","remote":"not_configured"}"#,
    ),
    (RemoteState::Up, r#"{"status":"ok","remote":"up"}"#),
    (
        RemoteState::LoginRequired,
        r#"{"status":"ok","remote":"login_required"}"#,
    ),
    (RemoteState::Down, r#"{"status":"ok","remote":"down"}"#),
    (
        RemoteState::Unknown,
        r#"{"status":"ok","remote":"unknown"}"#,
    ),
];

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
    let status = resp.status();
    let h = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, h, body)
}

/// Health stays open whatever credential, or junk, the caller sends: an invalid token never
/// turns the remote state into a 401, for any state.
#[tokio::test]
async fn health_ignores_junk_credentials_for_every_state() {
    let junk: [&[(&str, &str)]; 5] = [
        &[],
        &[("authorization", "Bearer not-a-token")],
        &[("authorization", "Basic Zm9vOmJhcg==")],
        &[("authorization", "")],
        &[("cookie", "wl_session=forged")],
    ];
    // What the bare router does with each credential is the baseline: the field must not
    // change the access decision.
    for headers in junk {
        let (plain, ..) = send(&bare(), Method::GET, "/api/v1/health", headers).await;
        for (state, expected) in BODIES {
            let app = with_remote_status(bare(), MemoryRemoteStatus::new(state));
            let (status, _, body) = send(&app, Method::GET, "/api/v1/health", headers).await;
            assert_eq!(status, plain, "{state:?} {headers:?}");
            if status == StatusCode::OK {
                assert_eq!(&body[..], expected.as_bytes(), "{state:?} {headers:?}");
            }
        }
    }
}

/// The field changes nothing but the body: every response header of the wired health route
/// equals the bare one's except the length.
#[tokio::test]
async fn wiring_a_source_changes_no_header_of_health() {
    let (_, plain, _) = send(&bare(), Method::GET, "/api/v1/health", &[]).await;
    for (state, _) in BODIES {
        let app = with_remote_status(bare(), MemoryRemoteStatus::new(state));
        let (_, wired, _) = send(&app, Method::GET, "/api/v1/health", &[]).await;
        let strip = |h: &HeaderMap| {
            let mut v: Vec<(String, String)> = h
                .iter()
                .filter(|(k, _)| *k != header::CONTENT_LENGTH)
                .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()))
                .collect();
            v.sort();
            v
        };
        assert_eq!(strip(&wired), strip(&plain), "{state:?}");
        assert_eq!(
            wired.get(header::CONTENT_TYPE).unwrap(),
            "application/json",
            "{state:?}"
        );
    }
}

/// HEAD: same status as GET, no body, whatever the state.
#[tokio::test]
async fn head_has_no_body_for_any_state() {
    for (state, _) in BODIES {
        let app = with_remote_status(bare(), MemoryRemoteStatus::new(state));
        let (get_status, ..) = send(&app, Method::GET, "/api/v1/health", &[]).await;
        let (status, _, body) = send(&app, Method::HEAD, "/api/v1/health", &[]).await;
        assert_eq!(status, get_status, "{state:?}");
        assert!(body.is_empty(), "{state:?}: {body:?}");
    }
}

/// Path variants that need a token, and other routes, never carry the remote state: only the
/// one open route discloses it.
#[tokio::test]
async fn no_other_unauthenticated_answer_carries_the_remote_state() {
    let app = with_remote_status(bare(), MemoryRemoteStatus::new(RemoteState::LoginRequired));
    for p in [
        "/api/v1/health/",
        "/API/v1/health",
        "/api/v1//health",
        "/api/v1/health/x",
        "/api/v1/health%2F",
        "/api/v1/openapi.json",
        "/api/v1/cameras",
        "/api/v1/nope",
        "/",
    ] {
        let (status, _, body) = send(&app, Method::GET, p, &[]).await;
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("login_required"), "{p}: {status} {text}");
        assert!(!text.contains("\"remote\""), "{p}: {status} {text}");
    }
}

/// Wire values cross-checked against core's own spelling (an oracle besides the literals).
#[tokio::test]
async fn the_wire_value_equals_cores_as_str_for_every_state() {
    for (state, _) in BODIES {
        let app = with_remote_status(bare(), MemoryRemoteStatus::new(state));
        let (_, _, body) = send(&app, Method::GET, "/api/v1/health", &[]).await;
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let obj = v.as_object().unwrap();
        assert_eq!(obj.len(), 2, "{state:?}: {v}");
        assert_eq!(obj["status"], "ok");
        assert_eq!(obj["remote"], state.as_str(), "{state:?}");
    }
}

/// A source that is read on every request and counts the reads: one read per GET, and the
/// state is read live (no caching at layer time).
struct Counting {
    reads: Arc<std::sync::atomic::AtomicUsize>,
}

impl RemoteStatus for Counting {
    fn current(&self) -> RemoteState {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        RemoteState::Up
    }
}

#[tokio::test]
async fn the_source_is_read_once_per_health_request_and_never_by_other_routes() {
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = with_remote_status(
        bare(),
        Counting {
            reads: reads.clone(),
        },
    );
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    for p in [
        "/api/v1/cameras",
        "/api/v1/openapi.json",
        "/",
        "/api/v1/health/",
    ] {
        send(&app, Method::GET, p, &[]).await;
    }
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    for n in 1..=3 {
        send(&app, Method::GET, "/api/v1/health", &[]).await;
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), n);
    }
}

/// Concurrent readers while the source flips: every body is one of the five literal bodies.
#[tokio::test]
async fn concurrent_requests_see_only_whole_bodies_while_the_state_flips() {
    let fake = MemoryRemoteStatus::new(RemoteState::Up);
    let app = with_remote_status(bare(), fake.clone());
    let mut tasks = Vec::new();
    for _ in 0..32 {
        let app = app.clone();
        tasks.push(tokio::spawn(async move {
            let mut out = Vec::new();
            for _ in 0..8 {
                let (_, _, body) = send(&app, Method::GET, "/api/v1/health", &[]).await;
                out.push(body);
            }
            out
        }));
    }
    for (state, _) in BODIES.iter().cycle().take(200) {
        fake.set(*state);
        tokio::task::yield_now().await;
    }
    for t in tasks {
        for body in t.await.unwrap() {
            assert!(
                BODIES.iter().any(|(_, b)| b.as_bytes() == &body[..]),
                "{body:?}"
            );
        }
    }
}

/// The `OpenAPI` document served by the router describes exactly the five wire values, and the
/// field is required.
#[test]
fn the_openapi_snapshot_lists_exactly_the_five_values_and_requires_remote() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/openapi.json"
    ))
    .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let schemas = &doc["components"]["schemas"];
    let health = &schemas["Health"];
    let mut props: Vec<&String> = health["properties"].as_object().unwrap().keys().collect();
    props.sort();
    assert_eq!(props, ["remote", "status"]);
    let required: Vec<&str> = health["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(required.contains(&"remote"), "{required:?}");
    let dto = &schemas["RemoteStateDto"];
    let values: Vec<&str> = dto["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        values,
        ["not_configured", "up", "login_required", "down", "unknown"]
    );
    assert_eq!(dto["type"], "string");
    // The open path stays open in the document: the health operation declares no security
    // requirement that a client would honour by sending a token.
    let op = &doc["paths"]["/api/v1/health"]["get"];
    assert!(op.is_object(), "{op}");
    if let Some(sec) = op.get("security") {
        let arr = sec.as_array().unwrap();
        assert!(
            arr.iter()
                .any(|s| s.as_object().is_some_and(serde_json::Map::is_empty)),
            "health must stay optional-auth: {sec}"
        );
    }
}
