//! `GET` and `DELETE /api/v1/session`, and the session side of the one authentication layer
//! (`auth`, ADR 0009 sections 3, 4 and 6): [`SessionService`] implements [`SessionAuth`], and the
//! handlers read the caller the layer put in the request instead of authenticating themselves.

use std::sync::Arc;

use super::SessionUsers;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, Method, StatusCode};
use axum::response::Response;
use wardenlens_core::auth_store::{AuthStoreError, SessionStore};
use wardenlens_core::session::{SessionId, SessionRecord};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::UserRecord;

use super::{
    LAST_SEEN_WRITE_MS, Refusal, SessionService, bootstrap_response, no_store, unauthorized,
    unavailable,
};
use crate::auth::{BoxFuture, CookieChecks, SessionAuth, session_of};
use crate::error::{ErrorBody, coded_response};
use crate::revalidation::{CheckError, Verdict};
use crate::session_codec::{csrf_matches, digest, read_session_cookie};

const CSRF_HEADER: HeaderName = HeaderName::from_static("x-wardenlens-csrf");
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// A request that carried a valid, live session.
#[derive(Clone)]
pub(crate) struct Authed {
    pub(crate) id: SessionId,
    pub(crate) session: SessionRecord,
    pub(crate) user: UserRecord,
    /// The instant the request was authenticated at.
    pub(crate) now: UnixMs,
}

impl<U, S> SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    /// Authenticates from the session cookie (the layer only calls this without an
    /// `Authorization` header, ADR 0009 section 4.1). Every `401` is the same and none clears the
    /// cookie: another tab may have a new session by now, and the answer to a request with the old
    /// one would delete its cookie (ADR 0020 section 2).
    async fn authenticate_cookie(&self, headers: &HeaderMap) -> Result<Authed, Refusal> {
        let id =
            read_session_cookie(headers, self.cookie).ok_or_else(|| Box::new(unauthorized()))?;
        let ended = || Box::new(unauthorized());
        let found = self.sessions.find(&digest(&id)).await.map_err(|e| {
            tracing::error!(cause = %e, "session lookup failed");
            Box::new(unavailable())
        })?;
        let session = found.ok_or_else(ended)?;
        let now =
            UnixMs::new(self.clock.now().as_unix_millis()).map_err(|_| Box::new(unavailable()))?;
        if session.has_ended(now) {
            return Err(ended());
        }
        let user = self.users.find(session.user_id).await.map_err(|e| {
            tracing::error!(cause = %e, "session user lookup failed");
            Box::new(unavailable())
        })?;
        let user = user.filter(|u| !u.disabled).ok_or_else(ended)?;
        Ok(Authed {
            id,
            session,
            user,
            now,
        })
    }

    /// The session's standing now, without touching it: `Revoked` when the row is gone, past its
    /// end, or its user is missing or disabled (the same rules as
    /// [`authenticate_cookie`](Self::authenticate_cookie)); a store error is [`CheckError`].
    async fn revalidate_session(&self, id: &SessionId) -> Result<Verdict, CheckError> {
        let check_error = |e: AuthStoreError| match e {
            AuthStoreError::Busy => CheckError::StoreBusy,
            _ => CheckError::StoreFailed,
        };
        let Some(session) = self
            .sessions
            .find_authenticated(&digest(id))
            .await
            .map_err(check_error)?
        else {
            return Ok(Verdict::Revoked);
        };
        let now =
            UnixMs::new(self.clock.now().as_unix_millis()).map_err(|_| CheckError::StoreFailed)?;
        if session.has_ended(now) {
            return Ok(Verdict::Revoked);
        }
        let user = self
            .users
            .find(session.user_id)
            .await
            .map_err(check_error)?;
        Ok(match user {
            Some(u) if !u.disabled => Verdict::Valid,
            _ => Verdict::Revoked,
        })
    }

    /// Moves the last use and the end of the session, at most once a minute (ADR 0020 section 1).
    /// Called only **after** the request has passed its checks, so a refused request (a failed
    /// CSRF or Origin check) never keeps a session alive. The store writes only to a session that
    /// still exists, so a use cannot undo a logout in the same moment. A failed write only makes
    /// the end earlier, never later, and the caller then keeps the stored times; it is logged,
    /// sampled.
    async fn touch_session(&self, a: &mut Authed) {
        let stale =
            a.now.as_i64().saturating_sub(a.session.last_seen.as_i64()) >= LAST_SEEN_WRITE_MS;
        if !stale {
            return;
        }
        // An end past the year 2099 cannot be stored: the session keeps the end it has.
        let Ok(usage) = a.session.used_at(a.now, &self.cfg.limits) else {
            return;
        };
        let written = self
            .sessions
            .flush_last_seen(std::slice::from_ref(&usage))
            .await;
        match written {
            Ok(()) => a.session.touch(&usage),
            Err(e) if self.sample_flush_failure() => {
                tracing::warn!(cause = %e, "could not write last_seen through (sampled)");
            }
            Err(_) => {}
        }
    }

    /// `Origin`: the one allowed header; absent is fine unless `required`; present must be in the
    /// allowed set (`null`, malformed and duplicated values never are).
    fn check_origin_rule(
        headers: &HeaderMap,
        allowed: bool,
        required: bool,
    ) -> Result<(), Refusal> {
        let present = headers.contains_key(axum::http::header::ORIGIN);
        if (present || required) && !allowed {
            return Err(Box::new(coded_response(
                StatusCode::FORBIDDEN,
                "origin_not_allowed",
            )));
        }
        Ok(())
    }

    fn check_fetch_site(headers: &HeaderMap) -> Result<(), Refusal> {
        let mut sites = headers.get_all(SEC_FETCH_SITE).iter();
        if let Some(site) = sites.next() {
            let single = sites.next().is_none();
            if !(single && matches!(site.as_bytes(), b"same-origin" | b"none")) {
                return Err(Box::new(coded_response(
                    StatusCode::FORBIDDEN,
                    "csrf_failed",
                )));
            }
        }
        Ok(())
    }

    /// The checks of a cookie caller, in the order of section 6.1 step 5: `Sec-Fetch-Site` (when
    /// present: `same-origin` or `none`), `Origin`, then the CSRF header when `checks` asks.
    fn check_cookie_request(
        &self,
        headers: &HeaderMap,
        id: &SessionId,
        checks: CookieChecks,
    ) -> Result<(), Refusal> {
        Self::check_fetch_site(headers)?;
        Self::check_origin_rule(headers, self.origin_allowed(headers), checks.require_origin)?;
        if !checks.require_csrf {
            return Ok(());
        }
        let mut tokens = headers.get_all(CSRF_HEADER).iter();
        let presented = tokens.next().filter(|_| tokens.next().is_none());
        let ok = presented
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| csrf_matches(&self.cfg.csrf_key, id, t));
        if ok {
            Ok(())
        } else {
            Err(Box::new(coded_response(
                StatusCode::FORBIDDEN,
                "csrf_failed",
            )))
        }
    }
}

impl<U, S> SessionAuth for SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    fn authenticate<'a>(
        &'a self,
        headers: &'a HeaderMap,
    ) -> BoxFuture<'a, Result<Authed, Refusal>> {
        Box::pin(self.authenticate_cookie(headers))
    }

    fn check_cookie(
        &self,
        headers: &HeaderMap,
        id: &SessionId,
        checks: CookieChecks,
    ) -> Result<(), Refusal> {
        self.check_cookie_request(headers, id, checks)
    }

    fn check_fresh(&self, headers: &HeaderMap, caller: &Authed) -> Result<(), Refusal> {
        if self.fresh.is_fresh(&caller.session.digest, headers) {
            return Ok(());
        }
        Err(Box::new(coded_response(
            StatusCode::FORBIDDEN,
            "fresh_check_required",
        )))
    }

    fn check_origin(&self, headers: &HeaderMap) -> Result<(), Refusal> {
        Self::check_origin_rule(headers, self.origin_allowed(headers), false)
    }

    fn revalidate<'a>(&'a self, id: &'a SessionId) -> BoxFuture<'a, Result<Verdict, CheckError>> {
        Box::pin(self.revalidate_session(id))
    }

    fn touch<'a>(&'a self, caller: &'a mut Authed) -> BoxFuture<'a, ()> {
        Box::pin(self.touch_session(caller))
    }
}

/// The session of the caller: user, role, environment and the CSRF token. Sends the cookie again
/// with a new `Max-Age`; no other route does (ADR 0020 section 1).
#[utoipa::path(
    get,
    path = "/api/v1/session",
    responses(
        (status = 200, description = "The session bootstrap; `Set-Cookie` renews the cookie (same value)", body = super::Bootstrap),
        (status = 401, description = "No valid session; the cookie stays", body = ErrorBody),
        (status = 403, description = "`origin_not_allowed` (an `Origin` that is not allowed) or `csrf_failed` (a `Sec-Fetch-Site` that is not `same-origin` or `none`)", body = ErrorBody),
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
    let a = match session_of(&req) {
        Ok(a) => a,
        Err(resp) => return *resp,
    };
    let body = svc.bootstrap(&a.user, &a.id, &a.session);
    // The framework hands a `HEAD` to this handler too; only a page load, a `GET`, renews.
    let cookie =
        (req.method() == Method::GET).then(|| svc.session_cookie(&a.id, &a.session, a.now));
    bootstrap_response(body, cookie)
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
    let a = match session_of(&req) {
        Ok(a) => a,
        Err(resp) => return *resp,
    };
    if let Err(e) = svc.sessions.delete(&a.session.digest).await {
        tracing::error!(cause = %e, "logout could not delete the session");
        return unavailable();
    }
    svc.fresh.forget(&a.session.digest);
    tracing::info!(user = a.user.id.get(), "logout");
    let mut resp = axum::response::IntoResponse::into_response(StatusCode::NO_CONTENT);
    if let Ok(v) = axum::http::HeaderValue::from_str(&svc.clearing()) {
        resp.headers_mut().append(axum::http::header::SET_COOKIE, v);
    }
    no_store(&mut resp);
    resp
}
