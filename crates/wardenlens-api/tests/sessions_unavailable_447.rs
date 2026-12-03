//! `router_with_sessions_unavailable` (#447): the cookie routes answer `503` for every method,
//! with or without credentials; the token API, health, the UI and the headers are unchanged.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use wardenlens_api::router_with_sessions_unavailable;
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, StorageStatusError};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};

struct NoTokens;

impl TokenStore for NoTokens {
    fn find(
        &self,
        _id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        std::future::ready(Ok(None))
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

fn app() -> Router {
    router_with_sessions_unavailable(
        Arc::new(NoTokens),
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        NoFiles,
        None,
    )
}

struct NoFiles;

impl wardenlens_core::storage::SegmentFiles for NoFiles {
    type Handle = std::io::Empty;
    fn open_segment(
        &self,
        _id: wardenlens_core::storage::SegmentId,
    ) -> Result<
        wardenlens_core::storage::OpenedSegment<Self::Handle>,
        wardenlens_core::storage::SegmentOpenError,
    > {
        Err(wardenlens_core::storage::SegmentOpenError::NotFound)
    }
}

async fn send(method: Method, path: &str, cookie: Option<&str>) -> Response<Body> {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    app().oneshot(b.body(Body::empty()).unwrap()).await.unwrap()
}

#[tokio::test]
async fn every_method_on_the_cookie_routes_is_503_with_the_fixed_code() {
    for path in ["/api/v1/session", "/api/v1/me/preferences"] {
        for method in [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
        ] {
            // A cookie, a bogus one or none: the answer is the same and nothing is read.
            for cookie in [None, Some("__Host-wl_session=garbage")] {
                let resp = send(method.clone(), path, cookie).await;
                assert_eq!(
                    resp.status(),
                    StatusCode::SERVICE_UNAVAILABLE,
                    "{method} {path}"
                );
                assert!(
                    resp.headers().contains_key("x-content-type-options"),
                    "the security headers stay outermost: {method} {path}"
                );
                assert!(resp.headers().get("set-cookie").is_none());
                // Permanent until restart: no `Retry-After`, so no client polls.
                assert!(resp.headers().get("retry-after").is_none());
                assert_eq!(
                    resp.headers()
                        .get("cache-control")
                        .map(axum::http::HeaderValue::as_bytes),
                    Some(b"no-store".as_slice())
                );
                let body = resp.into_body().collect().await.unwrap().to_bytes();
                assert_eq!(&body[..], br#"{"error":"unavailable"}"#);
            }
        }
    }
}

#[tokio::test]
async fn the_token_api_and_health_are_unchanged() {
    assert_eq!(
        send(Method::GET, "/api/v1/health", None).await.status(),
        StatusCode::OK
    );
    // The token API still needs its token: no token is 401, not 503.
    assert_eq!(
        send(Method::GET, "/api/v1/cameras", None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    // Other paths below the session path are not the session routes.
    assert_eq!(
        send(Method::GET, "/api/v1/session/x", None).await.status(),
        StatusCode::UNAUTHORIZED
    );
}
