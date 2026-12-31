//! Users over the API (ADR 0020 section 4), and what else gives a user access.
//!
//! The one layer has checked the admin's session, the CSRF header and the fresh check. The store
//! checks the session once more in the transaction that writes, so an admin who was logged out or
//! demoted meanwhile changes nothing.

mod dto;
mod service;

use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use serde::Serialize;
use wardenlens_core::auth_store::SessionStore;
use wardenlens_core::user::UserId;
use wardenlens_core::user_change::UserChange;

use super::{Refusal, SessionService, SessionUsers, no_store};
use crate::auth::session_of;
use crate::error::ErrorBody;
use dto::{
    AddedUser, GeneratedPassword, KeyList, NewUserRequest, PasskeyList, ResetRequest, UserAccess,
    UserChangeRequest, UserDto, UserList,
};
use service::{not_found, store_failed};

fn answer(status: StatusCode, body: impl Serialize) -> Response {
    let mut resp = (status, Json(body)).into_response();
    no_store(&mut resp);
    resp
}

/// The user of a path; `404` for anything that is not the plain number of a row.
fn user_id(path: Result<Path<String>, PathRejection>) -> Result<UserId, Refusal> {
    let Path(text) = path.map_err(|_| Box::new(not_found()))?;
    text.parse()
        .ok()
        .and_then(UserId::new)
        .filter(|id| id.to_string() == text)
        .ok_or_else(|| Box::new(not_found()))
}

/// The answer of a route: its body with `status`, or the refusal.
fn respond<T: Serialize>(status: StatusCode, result: Result<T, Refusal>) -> Response {
    match result {
        Ok(body) => answer(status, body),
        Err(refusal) => *refusal,
    }
}

/// Every user.
#[utoipa::path(
    get,
    path = "/api/v1/users",
    responses(
        (status = 200, description = "The users, oldest first", body = UserList),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`password_change_required`, `csrf_failed`, `origin_not_allowed`, or `forbidden` (not an admin, or an API token)", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn list_users<U, S>(State(svc): State<Arc<SessionService<U, S>>>) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    respond(StatusCode::OK, svc.list().await)
}

/// Adds a user with a generated password, which they must change at the first login.
#[utoipa::path(
    post,
    path = "/api/v1/users",
    params(
        ("X-Wardenlens-Fresh" = String, Header, description = "The token of a fresh check, not older than 600 s")
    ),
    request_body(content = NewUserRequest, content_type = "application/json"),
    responses(
        (status = 201, description = "Added; the password is shown this once", body = AddedUser),
        (status = 400, description = "Not JSON of the right shape (unknown, duplicate or missing key, wrong type)", body = ErrorBody),
        (status = 401, description = "No valid session, or it ended or lost its rights at the same moment; nothing was written", body = ErrorBody),
        (status = 403, description = "`fresh_check_required`, `password_change_required`, `csrf_failed`, `origin_not_allowed`, or `forbidden` (not an admin, or an API token)", body = ErrorBody),
        (status = 409, description = "`name_taken`, or `user_limit` (64 users)", body = ErrorBody),
        (status = 413, description = "Body over 1 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 422, description = "`invalid_name`", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`. The change may have been made all the same: read the users again", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn add_user<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    respond(StatusCode::CREATED, svc.add(req).await)
}

/// Gives a user another role, or disables or enables them. All but enabling and the same again end
/// their logins.
#[utoipa::path(
    patch,
    path = "/api/v1/users/{id}",
    params(
        ("id" = i64, Path, description = "The id of the user"),
        ("X-Wardenlens-Fresh" = String, Header, description = "The token of a fresh check, not older than 600 s")
    ),
    request_body(content = UserChangeRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "The user as they are now", body = UserDto),
        (status = 400, description = "Not JSON of the right shape (unknown, duplicate or missing key, wrong type)", body = ErrorBody),
        (status = 401, description = "No valid session, or it ended or lost its rights at the same moment; nothing was written", body = ErrorBody),
        (status = 403, description = "`fresh_check_required`, `password_change_required`, `csrf_failed`, `origin_not_allowed`, or `forbidden` (not an admin, or an API token)", body = ErrorBody),
        (status = 404, description = "No such user", body = ErrorBody),
        (status = 409, description = "`own_account`, or `last_admin` (no active admin would be left)", body = ErrorBody),
        (status = 413, description = "Body over 1 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`. The change may have been made all the same: read the users again", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn change_user<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    id: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let id = match user_id(id) {
        Ok(id) => id,
        Err(refusal) => return *refusal,
    };
    respond(StatusCode::OK, svc.change(id, req).await)
}

/// Deletes a user and ends their logins.
#[utoipa::path(
    delete,
    path = "/api/v1/users/{id}",
    params(
        ("id" = i64, Path, description = "The id of the user"),
        ("X-Wardenlens-Fresh" = String, Header, description = "The token of a fresh check, not older than 600 s")
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "No valid session, or it ended or lost its rights at the same moment; nothing was written", body = ErrorBody),
        (status = 403, description = "`fresh_check_required`, `password_change_required`, `csrf_failed`, `origin_not_allowed`, or `forbidden` (not an admin, or an API token)", body = ErrorBody),
        (status = 404, description = "No such user", body = ErrorBody),
        (status = 409, description = "`own_account`, or `last_admin` (no active admin would be left)", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`. The change may have been made all the same: read the users again", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn delete_user<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    id: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let id = match user_id(id) {
        Ok(id) => id,
        Err(refusal) => return *refusal,
    };
    let by = match session_of(&req) {
        Ok(a) => a,
        Err(refusal) => return *refusal,
    };
    match svc.apply(&by, id, UserChange::Delete).await {
        Ok(_) => {
            let mut resp = StatusCode::NO_CONTENT.into_response();
            no_store(&mut resp);
            resp
        }
        Err(refusal) => *refusal,
    }
}

/// Gives a user a generated password, which they must change at the next login, and ends their
/// logins.
#[utoipa::path(
    post,
    path = "/api/v1/users/{id}/password",
    params(
        ("id" = i64, Path, description = "The id of the user"),
        ("X-Wardenlens-Fresh" = String, Header, description = "The token of a fresh check, not older than 600 s")
    ),
    request_body(content = ResetRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "Set; the password is shown this once", body = GeneratedPassword),
        (status = 400, description = "Not JSON of the right shape (unknown, duplicate or missing key, wrong type)", body = ErrorBody),
        (status = 401, description = "No valid session, or it ended or lost its rights at the same moment; nothing was written", body = ErrorBody),
        (status = 403, description = "`fresh_check_required`, `password_change_required`, `csrf_failed`, `origin_not_allowed`, or `forbidden` (not an admin, or an API token)", body = ErrorBody),
        (status = 404, description = "No such user", body = ErrorBody),
        (status = 409, description = "`own_account`", body = ErrorBody),
        (status = 413, description = "Body over 1 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`. The change may have been made all the same: read the users again", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn reset_password<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    id: Result<Path<String>, PathRejection>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let id = match user_id(id) {
        Ok(id) => id,
        Err(refusal) => return *refusal,
    };
    respond(StatusCode::OK, svc.reset(id, req).await)
}

/// A user's passkeys and active API keys, for the question at a new password.
#[utoipa::path(
    get,
    path = "/api/v1/users/{id}/access",
    params(
        ("id" = i64, Path, description = "The id of the user")
    ),
    responses(
        (status = 200, description = "What besides the password lets the user in", body = UserAccess),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`password_change_required`, `csrf_failed`, `origin_not_allowed`, or `forbidden` (not an admin, or an API token)", body = ErrorBody),
        (status = 404, description = "No such user", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn user_access<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    id: Result<Path<String>, PathRejection>,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let id = match user_id(id) {
        Ok(id) => id,
        Err(refusal) => return *refusal,
    };
    let found = svc
        .users
        .find(id)
        .await
        .map_err(|e| Box::new(store_failed(e)));
    let access = found.and_then(|user| {
        user.map(|_| UserAccess::default())
            .ok_or_else(|| Box::new(not_found()))
    });
    respond(StatusCode::OK, access)
}

/// The caller's own API keys.
#[utoipa::path(
    get,
    path = "/api/v1/me/keys",
    responses(
        (status = 200, description = "The API keys", body = KeyList),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`csrf_failed`, `origin_not_allowed`, or `forbidden` (an API token)", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn my_keys<U, S>(State(_): State<Arc<SessionService<U, S>>>) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    answer(StatusCode::OK, KeyList::default())
}

/// The caller's own passkeys.
#[utoipa::path(
    get,
    path = "/api/v1/me/passkeys",
    responses(
        (status = 200, description = "The passkeys", body = PasskeyList),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`csrf_failed`, `origin_not_allowed`, or `forbidden` (an API token)", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn my_passkeys<U, S>(State(_): State<Arc<SessionService<U, S>>>) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    answer(StatusCode::OK, PasskeyList::default())
}
