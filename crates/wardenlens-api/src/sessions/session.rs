//! `GET` and `DELETE /api/v1/session`, and the session authentication the preferences routes
//! share (ADR 0009 sections 3 and 4). #293 replaces [`SessionService::authenticate`] and
//! [`SessionService::check_unsafe`] with the one authentication layer.

use std::sync::Arc;

use super::SessionUsers;
use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::response::Response;
use wardenlens_core::auth_store::SessionStore;
use wardenlens_core::session::{SessionId, SessionRecord, SessionState};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::UserRecord;

use super::{
    LAST_SEEN_WRITE_MS, Refusal, SessionService, bootstrap_response, no_store, unauthorized,
    unavailable,
};
use crate::error::{ErrorBody, coded_response};
use crate::session_codec::{csrf_matches, digest, read_session_cookie};

const CSRF_HEADER: HeaderName = HeaderName::from_static("x-wardenlens-csrf");
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// A request that carried a valid, live session.
pub(super) struct Authed {
    pub(super) id: SessionId,
    pub(super) session: SessionRecord,
    pub(super) user: UserRecord,
}

impl<U, S> SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    /// Authenticates from the session cookie. With an `Authorization` header present that header
    /// is the only credential considered, and a bearer token is not a session (ADR 0009 section
    /// 4.1), so it is a `401` here. No cookie, a duplicate, an oversized or malformed one is a
    /// `401` **without** a clearing header; a genuine session that has ended is a `401` that
    /// clears the cookie.
    pub(super) async fn authenticate(&self, headers: &HeaderMap) -> Result<Authed, Refusal> {
        if headers.contains_key(AUTHORIZATION) {
            return Err(Box::new(unauthorized(None)));
        }
        let id = read_session_cookie(headers, self.cookie)
            .ok_or_else(|| Box::new(unauthorized(None)))?;
        let ended = || Box::new(unauthorized(Some(self.clearing())));
        let found = self.sessions.find(&digest(&id)).await.map_err(|e| {
            tracing::error!(cause = %e, "session lookup failed");
            Box::new(unavailable())
        })?;
        let mut session = found.ok_or_else(ended)?;
        let now =
            UnixMs::new(self.clock.now().as_unix_millis()).map_err(|_| Box::new(unavailable()))?;
        if session.state(now, &self.cfg.limits) != SessionState::Active {
            return Err(ended());
        }
        let user = self.users.find(session.user_id).await.map_err(|e| {
            tracing::error!(cause = %e, "session user lookup failed");
            Box::new(unavailable())
        })?;
        let user = user.filter(|u| !u.disabled).ok_or_else(ended)?;
        self.touch(&mut session, now).await;
        Ok(Authed { id, session, user })
    }

    /// Advances `last_seen` and writes it through at most once a minute per session (#293's
    /// flusher replaces this). A failed write only makes expiry earlier, never later.
    async fn touch(&self, session: &mut SessionRecord, now: UnixMs) {
        let stale = now.as_i64().saturating_sub(session.last_seen.as_i64()) >= LAST_SEEN_WRITE_MS;
        if stale {
            session.touch(now);
            let _ = self
                .sessions
                .flush_last_seen(&[(session.digest.clone(), now)])
                .await;
        }
    }

    /// The checks of an unsafe cookie-authenticated request, in the order of section 6.1 step 5:
    /// `Sec-Fetch-Site` (when present: `same-origin` or `none`), `Origin` (required, in the set),
    /// then the CSRF header.
    pub(super) fn check_unsafe(&self, headers: &HeaderMap, id: &SessionId) -> Result<(), Refusal> {
        let csrf_failed = || Box::new(coded_response(StatusCode::FORBIDDEN, "csrf_failed"));
        let mut sites = headers.get_all(SEC_FETCH_SITE).iter();
        if let Some(site) = sites.next() {
            let single = sites.next().is_none();
            if !(single && matches!(site.as_bytes(), b"same-origin" | b"none")) {
                return Err(csrf_failed());
            }
        }
        if !self.origin_allowed(headers) {
            return Err(Box::new(coded_response(
                StatusCode::FORBIDDEN,
                "origin_not_allowed",
            )));
        }
        let mut tokens = headers.get_all(CSRF_HEADER).iter();
        let presented = tokens.next().filter(|_| tokens.next().is_none());
        let ok = presented
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| csrf_matches(&self.cfg.csrf_key, id, t));
        if ok { Ok(()) } else { Err(csrf_failed()) }
    }
}

/// The session of the caller: user, role, environment and the CSRF token.
#[utoipa::path(
    get,
    path = "/api/v1/session",
    responses(
        (status = 200, description = "The session bootstrap", body = super::Bootstrap),
        (status = 401, description = "No valid session; an ended session also clears the cookie", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn get_session<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    req: axum::extract::Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    match svc.authenticate(req.headers()).await {
        Ok(a) => {
            let body = svc.bootstrap(&a.user, &a.id, &a.session);
            bootstrap_response(body, None)
        }
        Err(resp) => *resp,
    }
}

/// Ends the caller's session.
#[utoipa::path(
    delete,
    path = "/api/v1/session",
    responses(
        (status = 204, description = "Logged out; the cookie is cleared"),
        (status = 401, description = "No valid session", body = ErrorBody),
        (status = 403, description = "`csrf_failed` or `origin_not_allowed`", body = ErrorBody),
        (status = 503, description = "Unavailable; `Retry-After: 5`", body = ErrorBody)
    ),
    security(("session_cookie" = []))
)]
pub(crate) async fn logout<U, S>(
    State(svc): State<Arc<SessionService<U, S>>>,
    req: axum::extract::Request,
) -> Response
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let a = match svc.authenticate(req.headers()).await {
        Ok(a) => a,
        Err(resp) => return *resp,
    };
    if let Err(resp) = svc.check_unsafe(req.headers(), &a.id) {
        return *resp;
    }
    if let Err(e) = svc.sessions.delete(&a.session.digest).await {
        tracing::error!(cause = %e, "logout could not delete the session");
        return unavailable();
    }
    tracing::info!(user = a.user.id.get(), "logout");
    let mut resp = axum::response::IntoResponse::into_response(StatusCode::NO_CONTENT);
    if let Ok(v) = axum::http::HeaderValue::from_str(&svc.clearing()) {
        resp.headers_mut().append(axum::http::header::SET_COOKIE, v);
    }
    no_store(&mut resp);
    resp
}
