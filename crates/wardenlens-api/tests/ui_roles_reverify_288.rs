//! Re-verification of #288 after merging #291: tokens of every role authenticate through
//! `router_with_ui` exactly as through `router`, and no `/api` route loses auth.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode, header};
use sha2::{Digest as _, Sha256};
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{UiAssets, UiFile, router, router_with_ui};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, StorageStatusError};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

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

const INDEX: &[u8] = b"<!doctype html><title>x</title>";

fn hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in Sha256::digest(data) {
        write!(out, "{b:02x}").ok();
    }
    out
}

fn ui() -> UiAssets {
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schema": 1, "index": "index.html", "openapi_sha256": hex(b"api"),
        "files": [{"name": "index.html", "size": INDEX.len(), "sha256": hex(INDEX)}]
    }))
    .unwrap();
    UiAssets::new(
        &manifest,
        vec![UiFile {
            name: "index.html".to_owned(),
            raw: Bytes::from_static(INDEX),
            gzip: None,
        }],
    )
    .unwrap()
}

/// A store holding one live token per role and one revoked token per role.
type Auths = Vec<(Role, String)>;

fn store() -> (Arc<Store>, Auths, Auths) {
    let store = Store::default();
    let mut live = Vec::new();
    let mut revoked = Vec::new();
    for role in [Role::Viewer, Role::Admin] {
        for rev in [false, true] {
            let t = Token::generate().unwrap();
            store.0.lock().unwrap().insert(
                t.id().to_string(),
                TokenRecord {
                    digest: t.secret().digest(),
                    revoked: rev,
                    role,
                },
            );
            let auth = format!("Bearer {}", t.expose());
            if rev {
                revoked.push((role, auth));
            } else {
                live.push((role, auth));
            }
        }
    }
    (Arc::new(store), live, revoked)
}

fn apps(store: &Arc<Store>) -> [(&'static str, Router); 2] {
    let files = wardenlens_core::storage::MemorySegmentFiles::new;
    [
        (
            "router",
            router(
                store.clone(),
                NoDir,
                NoStatus,
                NoStorage,
                common::NoLister,
                files(),
            ),
        ),
        (
            "router_with_ui",
            router_with_ui(
                store.clone(),
                NoDir,
                NoStatus,
                NoStorage,
                common::NoLister,
                files(),
                ui(),
            ),
        ),
    ]
}

async fn status(app: &Router, path: &str, auth: Option<&str>) -> StatusCode {
    let mut b = Request::builder().uri(path);
    if let Some(a) = auth {
        b = b.header(header::AUTHORIZATION, a);
    }
    app.clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

/// Every documented protected route plus an unknown `/api` path.
const PROTECTED: &[&str] = &[
    "/api/v1/cameras",
    "/api/v1/cameras/abc",
    "/api/v1/openapi.json",
    "/api/v1/recordings",
    "/api/v1/recordings/1/file",
    "/api/v1/storage",
    "/api/v1/nope",
    "/api/",
];

#[tokio::test]
async fn no_api_route_loses_auth_through_either_router_for_any_role() {
    let (store, live, revoked) = store();
    for (name, app) in apps(&store) {
        for p in PROTECTED {
            assert_eq!(
                status(&app, p, None).await,
                StatusCode::UNAUTHORIZED,
                "{name} {p} no token"
            );
            for (role, a) in &revoked {
                assert_eq!(
                    status(&app, p, Some(a)).await,
                    StatusCode::UNAUTHORIZED,
                    "{name} {p} revoked {role:?}"
                );
            }
            for (role, a) in &live {
                let mut bad = a.clone();
                bad.push('A');
                assert_eq!(
                    status(&app, p, Some(&bad)).await,
                    StatusCode::UNAUTHORIZED,
                    "{name} {p} tampered {role:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn tokens_of_every_role_authenticate_identically_through_both_routers() {
    let (store, live, _) = store();
    let [(_, plain), (_, with_ui)] = apps(&store);
    for p in PROTECTED {
        for (role, a) in &live {
            let s_plain = status(&plain, p, Some(a)).await;
            let s_ui = status(&with_ui, p, Some(a)).await;
            assert_ne!(s_ui, StatusCode::UNAUTHORIZED, "{p} {role:?} via ui");
            assert_eq!(s_plain, s_ui, "{p} {role:?}: routers disagree");
        }
    }
    for (role, a) in &live {
        assert_eq!(
            status(&with_ui, "/api/v1/openapi.json", Some(a)).await,
            StatusCode::OK,
            "{role:?}"
        );
    }
}

#[tokio::test]
async fn health_stays_open_and_ui_stays_public_with_role_tokens_present() {
    let (store, live, revoked) = store();
    let [(_, plain), (_, with_ui)] = apps(&store);
    assert_eq!(status(&plain, "/api/v1/health", None).await, StatusCode::OK);
    assert_eq!(
        status(&with_ui, "/api/v1/health", None).await,
        StatusCode::OK
    );
    // A bad or revoked credential on a public UI path is not a reason to refuse the page.
    for (_, a) in live.iter().chain(&revoked) {
        assert_eq!(status(&with_ui, "/", Some(a)).await, StatusCode::OK);
        assert_eq!(status(&with_ui, "/cameras", Some(a)).await, StatusCode::OK);
    }
}
