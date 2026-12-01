//! JSON error responses: `{"error": "<code>"}` and nothing else (no internal messages).

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;

/// Body of every error response.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ErrorBody {
    /// Machine-readable error code.
    error: &'static str,
}

/// The stable error code for a status. Deliberately coarse: no detail about causes.
pub(crate) fn code_for(status: StatusCode) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
        StatusCode::TOO_MANY_REQUESTS => "too_many_attempts",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
        StatusCode::REQUEST_TIMEOUT => "request_timeout",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::RANGE_NOT_SATISFIABLE => "range_not_satisfiable",
        StatusCode::SERVICE_UNAVAILABLE => "unavailable",
        s if s.is_server_error() => "internal_error",
        _ => "bad_request",
    }
}

/// A JSON error response with the given status.
pub(crate) fn error_response(status: StatusCode) -> Response {
    (
        status,
        Json(ErrorBody {
            error: code_for(status),
        }),
    )
        .into_response()
}

/// A JSON error response with an explicit code, for the statuses that have several (ADR 0009
/// section 6.3: `403` is `forbidden`, `origin_not_allowed`, `csrf_failed` or `insecure_transport`).
pub(crate) fn coded_response(status: StatusCode, code: &'static str) -> Response {
    (status, Json(ErrorBody { error: code })).into_response()
}
