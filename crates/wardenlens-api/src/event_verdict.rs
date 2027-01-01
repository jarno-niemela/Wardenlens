//! `POST /api/v1/events/{id}/verdict` (ADR 0017 section 8, ticket #841): an admin says that an event is no false alarm.
//!
//! The body is the JSON object `{"verdict":"real"}` and nothing else: another value, another or a repeated key, another shape
//! or more than [`MAX_BODY`] bytes is a `400`. The route answers `200` only when the verdict is stored. `503 unavailable` means that
//! nothing has changed, `503 not_known_yet` that the change has begun and may still come.
//!
//! The port comes with the events port ([`EventSettings::with_review`]); without it the route answers `503`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Json;
use axum::body::to_bytes;
use axum::extract::{Extension, Path, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wardenlens_core::events::{Event, EventId, EventReview, ReviewError};
use wardenlens_core::token_store::TokenId;
use wardenlens_core::user::PrincipalKey;

use crate::auth::{Caller, Principal};
use crate::error::{ErrorBody, coded_response, error_response};
use crate::events::{EventDto, EventSettings};
use crate::sessions::{is_json, unavailable};

/// The longest body that is read, in bytes.
pub(crate) const MAX_BODY: usize = 1024;

/// The verdicts that a user can give.
#[derive(Debug, Clone, Copy, ToSchema)]
#[schema(rename_all = "lowercase")]
pub(crate) enum UserVerdictDto {
    /// The event is no false alarm.
    Real,
}

impl UserVerdictDto {
    fn parse(text: &str) -> Option<Self> {
        (text == "real").then_some(Self::Real)
    }
}

/// What a user says about an event.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerdictRequest {
    // Text, because serde also reads an enum from an object.
    #[schema(value_type = UserVerdictDto)]
    verdict: String,
}

/// The event after a user's verdict. Later versions may add fields.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct VerdictResponse {
    /// The event as it is stored now.
    event: EventDto,
}

/// The object-safe view of [`EventReview`].
pub(crate) trait ReviewPort: Send + Sync {
    fn make_real(
        &self,
        id: EventId,
        by: PrincipalKey,
    ) -> Pin<Box<dyn Future<Output = Result<Event, ReviewError>> + Send + '_>>;
}

impl<R: EventReview + Send + Sync> ReviewPort for R {
    fn make_real(
        &self,
        id: EventId,
        by: PrincipalKey,
    ) -> Pin<Box<dyn Future<Output = Result<Event, ReviewError>> + Send + '_>> {
        Box::pin(EventReview::make_real(self, id, by))
    }
}

impl EventSettings {
    /// Lets an admin correct the verdict of an event. Without it that route answers `503`.
    #[must_use]
    pub fn with_review<R: EventReview + Send + Sync + 'static>(mut self, review: R) -> Self {
        self.review = Some(Arc::new(review));
        self
    }
}

/// The event id of the path: canonical decimal, 1 to `i64::MAX`.
fn parse_id(text: &str) -> Option<EventId> {
    let id = EventId::new(text.parse().ok()?).ok()?;
    // `u64` also reads "+7" and "007".
    (id.get().to_string() == text).then_some(id)
}

/// What `body` says. serde would also read a struct from an array.
fn parse_body(body: &[u8]) -> Option<UserVerdictDto> {
    if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let request: VerdictRequest = serde_json::from_slice(body).ok()?;
    UserVerdictDto::parse(&request.verdict)
}

/// Says that an event is no false alarm.
///
/// It is shown from then on, whatever the video analysis says later. The same again changes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/events/{id}/verdict",
    params(("id" = u64, Path, description = "Event id.", minimum = 1)),
    request_body(content = VerdictRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "Stored; the event as it is now", body = VerdictResponse),
        (status = 400, description = "Any other body, one over 1 KiB, or a malformed id", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "`forbidden` (not an admin), `csrf_failed` or `origin_not_allowed`; or `password_change_required` (the session's user must change a generated password first)", body = ErrorBody),
        (status = 404, description = "No such event", body = ErrorBody),
        (status = 409, description = "`not_motion`: only `motion` events are judged", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 500, description = "The event could not be changed", body = ErrorBody),
        (status = 503, description = "`unavailable`: nothing has changed, try again later (`Retry-After: 5`); `not_known_yet`: no result after 5 s, the event may still be changed", body = ErrorBody)
    )
)]
pub(crate) async fn set_event_verdict(
    settings: Option<Extension<EventSettings>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    if !is_json(req.headers()) {
        return error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let Some(id) = parse_id(&id) else {
        return error_response(StatusCode::BAD_REQUEST);
    };
    let body = to_bytes(req.into_body(), MAX_BODY).await;
    let Some(UserVerdictDto::Real) = body.ok().and_then(|b| parse_body(&b)) else {
        return error_response(StatusCode::BAD_REQUEST);
    };
    let Some(review) = settings.and_then(|Extension(s)| s.review) else {
        return unavailable();
    };
    let by = match caller.principal() {
        Principal::User(user) => PrincipalKey::User(user),
        Principal::Token(token) => match TokenId::parse(&token) {
            Ok(token) => PrincipalKey::Token(token),
            Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR),
        },
    };
    // The port logs who said so: only it knows whether the event is stored when nobody waits for this answer any more.
    match review.make_real(id, by).await {
        Ok(event) => {
            let event = EventDto::from_event(&event);
            Json(VerdictResponse { event }).into_response()
        }
        Err(ReviewError::UnknownEvent) => error_response(StatusCode::NOT_FOUND),
        Err(ReviewError::WrongKind) => coded_response(StatusCode::CONFLICT, "not_motion"),
        Err(ReviewError::Unavailable) => unavailable(),
        Err(ReviewError::NotKnownYet) => {
            coded_response(StatusCode::SERVICE_UNAVAILABLE, "not_known_yet")
        }
        Err(cause) => {
            tracing::error!(event = id.get(), %cause, "the verdict of a user could not be stored");
            error_response(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
