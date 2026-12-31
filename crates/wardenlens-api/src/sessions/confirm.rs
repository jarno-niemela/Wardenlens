//! The password asked again (ADR 0020 sections 4 and 5): `POST /api/v1/session/verify` and
//! `POST /api/v1/me/password`.
//!
//! Both take the way of a login: the same admission, hash queue and counters, with the name of the
//! session's user. So a copied cookie gives no more guesses than the login does. A wrong password
//! is a `403`: pages read a `401` as "logged out".

use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use utoipa::ToSchema;
use wardenlens_core::auth_store::SessionStore;
use wardenlens_core::user::check_password;

use super::fresh::FreshCheck;
use super::job::{self, Job, Outcome, Purpose};
use super::login::{Entered, granted, peer_ip, read_body};
use super::{
    Authed, MAX_CHANGE_BODY, Refusal, SessionService, SessionUsers, no_store, parse_object,
    unauthorized, unavailable,
};
use crate::auth::session_of;
use crate::error::{ErrorBody, coded_response, error_response};

/// Largest body of the fresh check, bytes. It leaves room for the answer of a passkey (#884).
const MAX_VERIFY_BODY: usize = 8192;

/// The body of the fresh check.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifyRequest {
    /// The password of the session's user; never logged.
    password: String,
}

/// The body of an own password change. Every field is required.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnPasswordRequest {
    /// The current password; never logged.
    current: String,
    /// The new one: 12 to 256 bytes, not the name of the user and not the current one.
    new: String,
    /// Whether the user's passkeys go too. There are none yet.
    #[expect(
        dead_code,
        reason = "required, but there is nothing to remove before #884"
    )]
    remove_passkeys: bool,
    /// Whether the user's API keys are revoked too. There are none yet.
    #[expect(
        dead_code,
        reason = "required, but there is nothing to revoke before #882"
    )]
    revoke_keys: bool,
}

/// A request whose password may be checked: who asks, the place in the admission and the body.
struct Asked<U, S, T> {
    caller: Authed,
    entered: Entered<U, S>,
    body: T,
}

impl<U, S> SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    /// The steps of a login up to its body. A body that is not read or not right costs the peer
    /// what it costs at the login.
    async fn asked<T: DeserializeOwned>(
        self: &Arc<Self>,
        req: Request,
        max_body: usize,
    ) -> Result<Asked<U, S, T>, Refusal> {
        let caller = session_of(&req)?;
        let ip = peer_ip(&req);
        self.check_head(req.headers(), ip, max_body)
            .map_err(|e| Box::new(e.response()))?;
        let entered = self.enter(ip)?;
        let bytes = read_body(req, max_body)
            .await
            .map_err(|e| Box::new(e.response()))?;
        let body = parse_object(&bytes)
            .ok_or_else(|| Box::new(error_response(StatusCode::BAD_REQUEST)))?;
        Ok(Asked {
            caller,
            entered,
            body,
        })
    }

    /// Checks the password of the session's user, as it was read before this request had a look at
    /// any password.
    async fn check_own_password(
        self: &Arc<Self>,
        caller: &Authed,
        mut entered: Entered<U, S>,
        password: SecretString,
        purpose: Purpose,
    ) -> Result<Outcome, Refusal> {
        let (reservation, name_digest) = self.reserve(caller.user.name.as_str(), &mut entered)?;
        let job = Job {
            reservation,
            admission: entered.admission,
            user: Some(caller.user.clone()),
            password,
            purpose,
            name_digest,
            peer: entered.ip,
        };
        Ok(job::run(self, job).await)
    }
}

fn verification_failed() -> Response {
    coded_response(StatusCode::FORBIDDEN, "verification_failed")
}

/// Asks the password again and gives the page a token for the changes that need a fresh check.
#[utoipa::path(
    post,
    path = "/api/v1/session/verify",
    request_body(content = VerifyRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "The password is right; the token of an earlier check of this session is over", body = FreshCheck),
        (status = 400, description = "Malformed body, unknown or missing key, or a missing or non-numeric `Content-Length`", body = ErrorBody),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`verification_failed` (a wrong password), `csrf_failed`, `origin_not_allowed`, `insecure_transport`, or `forbidden` (an API token)", body = ErrorBody),
        (status = 408, description = "The body was not complete within 2 s of the head", body = ErrorBody),
        (status = 413, description = "Body over 8 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 429, description = "Throttled together with the logins of this name; `Retry-After`", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn verify_session<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let asked = match svc.asked::<VerifyRequest>(req, MAX_VERIFY_BODY).await {
        Ok(a) => a,
        Err(refusal) => return *refusal,
    };
    let password = SecretString::from(asked.body.password);
    let checked = svc
        .check_own_password(&asked.caller, asked.entered, password, Purpose::Confirm)
        .await;
    match checked {
        Err(refusal) => *refusal,
        Ok(Outcome::Confirmed) => match svc
            .fresh
            .grant(&asked.caller.session.digest, asked.caller.user.id)
        {
            Ok(check) => {
                let mut resp = Json(check).into_response();
                no_store(&mut resp);
                resp
            }
            Err(e) => {
                tracing::error!(cause = %e, "no token for a fresh check");
                unavailable()
            }
        },
        Ok(Outcome::WrongPassword) => verification_failed(),
        Ok(Outcome::Unavailable) => unavailable(),
        // No outcome of this purpose.
        Ok(Outcome::UserChanged | Outcome::Granted(_)) => unauthorized(),
    }
}

/// Sets the caller's own password, ends all their logins and starts a new one for this page.
#[utoipa::path(
    post,
    path = "/api/v1/me/password",
    request_body(content = OwnPasswordRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "Changed; `Set-Cookie` carries the new session, and every other login of the user has ended", body = super::Bootstrap),
        (status = 400, description = "Malformed body, unknown or missing key, or a missing or non-numeric `Content-Length`", body = ErrorBody),
        (status = 401, description = "No valid session, or the user was changed at the same moment; nothing was written", body = ErrorBody),
        (status = 403, description = "`verification_failed` (a wrong current password), `csrf_failed`, `origin_not_allowed`, `insecure_transport`, or `forbidden` (an API token)", body = ErrorBody),
        (status = 408, description = "The body was not complete within 2 s of the head", body = ErrorBody),
        (status = 413, description = "Body over 1 KiB", body = ErrorBody),
        (status = 415, description = "Not `application/json`", body = ErrorBody),
        (status = 422, description = "`invalid_password`: the new password is not 12 to 256 bytes, holds a NUL, or is the name of the user or the current password", body = ErrorBody),
        (status = 429, description = "Throttled together with the logins of this name; `Retry-After`", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`. The password may have been changed all the same: ask `GET /api/v1/session` again", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn change_own_password<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    req: Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let asked = match svc.asked::<OwnPasswordRequest>(req, MAX_CHANGE_BODY).await {
        Ok(a) => a,
        Err(refusal) => return *refusal,
    };
    let Asked {
        caller,
        mut entered,
        body,
    } = asked;
    let (current, new) = (
        SecretString::from(body.current),
        SecretString::from(body.new),
    );
    let same = new.expose_secret() == current.expose_secret();
    if same || check_password(&caller.user.name, new.expose_secret()).is_err() {
        // Said before any password is checked: it is no guess, so it costs nothing.
        entered.admission.disarm();
        return coded_response(StatusCode::UNPROCESSABLE_ENTITY, "invalid_password");
    }
    let old = caller.session.digest.clone();
    let purpose = Purpose::OwnPassword {
        session: old.clone(),
        new,
    };
    match svc
        .check_own_password(&caller, entered, current, purpose)
        .await
    {
        Err(refusal) => *refusal,
        Ok(Outcome::Granted(g)) => {
            svc.fresh.forget(&old);
            granted(&svc, &g)
        }
        Ok(Outcome::WrongPassword) => verification_failed(),
        Ok(Outcome::Unavailable) => unavailable(),
        // `Confirmed` is no outcome of this purpose.
        Ok(Outcome::UserChanged | Outcome::Confirmed) => unauthorized(),
    }
}
