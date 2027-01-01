//! Route handlers. Each handler carries its `#[utoipa::path]`, so the `OpenAPI` document
//! is derived from the same definitions that serve requests.

use std::sync::Arc;

use axum::Json;
use axum::extract::Extension;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa::openapi::OpenApi;
use wardenlens_core::remote::{RemoteState, RemoteStatus};

/// Response body of the health endpoint.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct Health {
    /// Always `ok` when the service answers.
    status: &'static str,
    /// The remote-access state (ADR 0015 section 10). A fixed set of values; never an address, a
    /// name or a key.
    remote: RemoteStateDto,
}

/// The remote-access state as the health body spells it (ADR 0015 section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RemoteStateDto {
    /// Remote access is off (`remote.access = "none"`), or no source was wired.
    NotConfigured,
    /// tailscaled is running.
    Up,
    /// tailscaled needs a login or machine approval.
    LoginRequired,
    /// tailscaled is missing, refused, timed out or stopped.
    Down,
    /// Anything else.
    Unknown,
}

impl From<RemoteState> for RemoteStateDto {
    fn from(state: RemoteState) -> Self {
        match state {
            RemoteState::NotConfigured => Self::NotConfigured,
            RemoteState::Up => Self::Up,
            RemoteState::LoginRequired => Self::LoginRequired,
            RemoteState::Down => Self::Down,
            // `RemoteState` is `non_exhaustive`: a state this API does not know is `unknown`,
            // never a guess.
            _ => Self::Unknown,
        }
    }
}

/// Where the health route reads the remote-access state; set by [`crate::with_remote_status`].
#[derive(Clone)]
pub(crate) struct RemoteReader(Arc<dyn Fn() -> RemoteState + Send + Sync>);

impl RemoteReader {
    pub(crate) fn new<R: RemoteStatus + Send + Sync + 'static>(status: R) -> Self {
        Self(Arc::new(move || status.current()))
    }
}

/// Gives `router` the source of the `remote` field of the health body (ADR 0015 section 10). Call
/// it once, on the finished router. A router that never gets one reports `unknown`: nothing told
/// it, so it does not claim `not_configured`.
pub fn with_remote_status<R: RemoteStatus + Send + Sync + 'static>(
    router: axum::Router,
    status: R,
) -> axum::Router {
    router.layer(Extension(RemoteReader::new(status)))
}

/// Liveness probe. Unauthenticated; carries no version, build or camera data.
///
/// The only other field is the enumerated remote-access state: no address, name or key.
#[utoipa::path(
    get,
    path = "/api/v1/health",
    responses((status = 200, description = "Service is up", body = Health)),
    security(())
)]
pub(crate) async fn health(remote: Option<Extension<RemoteReader>>) -> Json<Health> {
    let remote = remote.map_or(RemoteState::Unknown, |Extension(reader)| (reader.0)());
    Json(Health {
        status: "ok",
        remote: remote.into(),
    })
}

/// The `OpenAPI` document of this API. Requires a bearer token.
#[utoipa::path(
    get,
    path = "/api/v1/openapi.json",
    responses(
        (status = 200, description = "OpenAPI 3 document"),
        (status = 401, description = "Missing or invalid bearer token", body = crate::error::ErrorBody),
        (status = 403, description = "With a session: `password_change_required` (the session's user must change a generated password first), `origin_not_allowed` or `csrf_failed`", body = crate::error::ErrorBody),
        (status = 503, description = "The token store did not answer within the request's deadline; `Retry-After: 5`", body = crate::error::ErrorBody)
    )
)]
pub(crate) async fn openapi_json(Extension(doc): Extension<Arc<OpenApi>>) -> Json<OpenApi> {
    Json(OpenApi::clone(&doc))
}
