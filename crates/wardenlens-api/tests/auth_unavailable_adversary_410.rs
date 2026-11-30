//! Adversary (#410): the authentication layer now answers `503` with `Retry-After: 5` when the
//! token lookup does not answer within its deadline, on **every** authenticated route. The
//! `OpenAPI` contract must say so for every route that documents the `401` of the same layer.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt as _;
mod common;

use wardenlens_api::router;
use wardenlens_api::token::Token;
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, StorageStatusError};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};

/// A store that never answers in time.
struct Wedged;

impl TokenStore for Wedged {
    fn find(
        &self,
        _id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        std::future::ready(Err(TokenStoreError::Unavailable))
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

/// The behaviour: a wedged lookup answers `503` with `Retry-After` on routes other than the
/// recordings listing (the camera list, the storage status, the document itself).
#[tokio::test]
async fn a_wedged_lookup_is_503_on_every_authenticated_route() {
    let token = Token::generate().unwrap();
    let auth = format!("Bearer {}", token.expose());
    for path in ["/api/v1/cameras", "/api/v1/storage", "/api/v1/openapi.json"] {
        let app = router(
            Arc::new(Wedged),
            NoDir,
            NoStatus,
            NoStorage,
            common::NoLister,
            wardenlens_core::storage::MemorySegmentFiles::new(),
        );
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::AUTHORIZATION, &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(
            resp.headers().get(header::RETRY_AFTER).unwrap(),
            "5",
            "{path}"
        );
    }
}

/// The contract: every operation that documents the authentication layer's `401` also documents
/// its `503` (the generated client of ADR 0010 handles only documented statuses).
#[test]
fn every_operation_that_documents_401_also_documents_the_auth_503() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut missing = Vec::new();
    for (route, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            let responses = op["responses"].as_object().unwrap();
            if responses.contains_key("401") && !responses.contains_key("503") {
                missing.push(format!("{method} {route}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "the auth layer's 503 is undocumented on: {missing:?}"
    );
}
