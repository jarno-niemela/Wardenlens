//! The one authentication layer (ADR 0009 section 6, SEC-10): a bearer token or a session
//! cookie, the role each route needs from the route table (`access`), and the `Origin`,
//! `Sec-Fetch-Site` and CSRF checks of a cookie caller.
//!
//! Every bearer failure (missing, malformed, unknown, revoked, wrong secret) yields the same
//! `401` with `WWW-Authenticate: Bearer` and the same body. Only the `Authorization` header and
//! the session cookie are consulted; a token in the query string is never read.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::header::{ALLOW, AUTHORIZATION, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use wardenlens_core::session::SessionId;
use wardenlens_core::token_store::{TokenId, TokenStore, TokenStoreError};
use wardenlens_core::user::{Role, UserId};

use crate::access::{Access, Csrf, Resolved, Row, WhileMustChange, is_unsafe, permits, resolve};
use crate::error::{coded_response, error_response};
use crate::revalidation::{CheckError, Credential, LookupStart, Revalidate, Verdict};
use crate::sessions::{Authed, Refusal};
use crate::token::{MAX_TOKEN_LEN, Token};

/// Longest `Authorization` header value looked at, in bytes (SEC-2, ADR 0004).
const MAX_HEADER_LEN: usize = MAX_TOKEN_LEN;
/// One in this many authentication failures is logged, so a flood cannot fill the log.
const LOG_FAILURE_EVERY: u64 = 64;

/// Shared state of the layer.
pub(crate) struct AuthState<S> {
    store: Arc<S>,
    sessions: Option<Arc<dyn SessionAuth>>,
    table: &'static [Row],
    /// Paths the router answers itself for every method and every credential (the `503`
    /// stand-ins of a service whose session key is damaged); empty otherwise.
    open: &'static [&'static str],
    auth_failures: AtomicU64,
    store_failures: AtomicU64,
}

impl<S> AuthState<S> {
    pub(crate) fn new(
        store: Arc<S>,
        sessions: Option<Arc<dyn SessionAuth>>,
        table: &'static [Row],
        open: &'static [&'static str],
    ) -> Self {
        Self {
            store,
            sessions,
            table,
            open,
            auth_failures: AtomicU64::new(0),
            store_failures: AtomicU64::new(0),
        }
    }
}

/// Extracts the single bearer token from the headers; the scheme is case-insensitive.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() || value.len() > MAX_HEADER_LEN {
        return None;
    }
    let (scheme, rest) = value.to_str().ok()?.split_once(' ')?;
    // RFC 7235: one or more spaces between scheme and credentials. A tab, a trailing
    // space or a second credential makes the token fail to parse.
    let token = rest.trim_start_matches(' ');
    scheme.eq_ignore_ascii_case("bearer").then_some(token)
}

enum Failure {
    /// The caller is not authenticated.
    Unauthorized,
    /// The token store failed; reported as an internal error without detail.
    Store,
    /// The store did not answer within the request's deadline: `503`, retry later.
    Unavailable,
}

async fn check<S: TokenStore>(
    store: &S,
    headers: &HeaderMap,
    parsed_id: &mut Option<String>,
) -> Result<(Role, String), Failure> {
    let token = bearer_token(headers)
        .and_then(|t| Token::parse(t).ok())
        .ok_or(Failure::Unauthorized)?;
    *parsed_id = Some(token.id().to_string());
    let record = store.find(token.id()).await.map_err(|e| match e {
        TokenStoreError::Unavailable => Failure::Unavailable,
        _ => Failure::Store,
    })?;
    // One `verify` on every path (a dummy digest for an unknown id), so the time is equal.
    let verified = token.verify(record.as_ref());
    match record {
        Some(r) if verified => Ok((r.role, token.id().to_string())),
        _ => Err(Failure::Unauthorized),
    }
}

/// A boxed, sendable future: the shape of the async calls of [`SessionAuth`], which must be
/// object-safe because the layer holds it behind a pointer.
pub(crate) use crate::revalidation::BoxFuture;

/// What a cookie-authenticated request must prove, from the route row and the method.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CookieChecks {
    /// `Origin` must be present (and allowed), not only allowed when present.
    pub(crate) require_origin: bool,
    /// The `X-Wardenlens-Csrf` header must be present and right.
    pub(crate) require_csrf: bool,
}

/// What the layer needs from the session side (ADR 0009 sections 3 and 4). Implemented by the
/// session service; absent when the router was built without sessions, in which case a cookie is
/// not a credential at all.
pub(crate) trait SessionAuth: Send + Sync {
    /// Authenticates from the session cookie. A refusal is the whole response: `401` (which never
    /// clears the cookie, ADR 0020 section 2) or `503`.
    fn authenticate<'a>(&'a self, headers: &'a HeaderMap)
    -> BoxFuture<'a, Result<Authed, Refusal>>;

    /// `Sec-Fetch-Site`, `Origin` and the CSRF header of a cookie caller, in that order.
    fn check_cookie(
        &self,
        headers: &HeaderMap,
        id: &SessionId,
        checks: CookieChecks,
    ) -> Result<(), Refusal>;

    /// Whether the request carries the token of a fresh check made by this session (ADR 0020
    /// section 5); `403 fresh_check_required` otherwise.
    fn check_fresh(&self, headers: &HeaderMap, caller: &Authed) -> Result<(), Refusal>;

    /// The `Origin` rule alone, for a bearer caller: when present it must be allowed.
    fn check_origin(&self, headers: &HeaderMap) -> Result<(), Refusal>;

    /// Looks the session up again for the event socket's 30 s re-validation (ADR 0007 section 9):
    /// whether it is still active and its user still enabled. Never advances `last_seen`, so a
    /// socket does not keep an idle session alive. A store failure is [`CheckError`], not a
    /// verdict.
    fn revalidate<'a>(&'a self, id: &'a SessionId) -> BoxFuture<'a, Result<Verdict, CheckError>>;

    /// Advances `last_seen`; called only after every check passed.
    fn touch<'a>(&'a self, caller: &'a mut Authed) -> BoxFuture<'a, ()>;
}

/// Who holds a long-lived resource of a request (ADR 0007 section 9: the one definition for every
/// WebSocket): the token id for a bearer token, the user id for a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Principal {
    /// An API token, by its id (never the secret).
    Token(String),
    /// A browser session, by its user.
    User(UserId),
}

/// Who a request acts as, inserted into the request's extensions for the handler once the layer
/// has authenticated it, checked its role and its cookie rules.
#[derive(Clone)]
pub(crate) enum Caller {
    /// A browser session.
    Session(Authed),
    /// An API token.
    Token {
        /// The token's role.
        role: Role,
        /// The token's id (never the secret): the principal of a bearer caller.
        id: String,
    },
}

impl Caller {
    /// Who holds a long-lived resource of this request: the token id for a bearer token, the user
    /// id for a session (ADR 0007 section 9: the one definition for every WebSocket).
    pub(crate) fn principal(&self) -> Principal {
        match self {
            Self::Session(a) => Principal::User(a.user.id),
            Self::Token { id, .. } => Principal::Token(id.clone()),
        }
    }

    /// What to look up again to learn whether this caller is still good (ADR 0007 section 9): the
    /// token id, or the session id (never a secret that is not already the credential itself).
    pub(crate) fn credential(&self) -> Credential {
        match self {
            Self::Session(a) => Credential::Session(a.id.clone()),
            Self::Token { id, .. } => Credential::Token(id.clone()),
        }
    }

    fn role(&self) -> Role {
        match self {
            Self::Session(a) => a.user.role,
            Self::Token { role, .. } => *role,
        }
    }
}

/// The session of a request that passed the layer, or `401` for a handler reached without it.
///
/// # Errors
/// The `401` response when the extension is missing (the layer was not applied): fail closed.
pub(crate) fn session_of(req: &Request) -> Result<Authed, Refusal> {
    match req.extensions().get::<Caller>() {
        Some(Caller::Session(a)) => Ok(a.clone()),
        _ => Err(Box::new(crate::sessions::unauthorized())),
    }
}

/// What the layer reports for a bearer attempt.
async fn bearer<S: TokenStore>(
    state: &AuthState<S>,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<(Role, String), Refusal> {
    let mut token_id = None;
    match check(state.store.as_ref(), headers, &mut token_id).await {
        Ok(found) => Ok(found),
        Err(Failure::Unauthorized) => {
            if sampled(&state.auth_failures) {
                tracing::warn!(?peer, ?token_id, "authentication failed (sampled)");
            }
            let mut resp = error_response(StatusCode::UNAUTHORIZED);
            resp.headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            Err(Box::new(resp))
        }
        Err(Failure::Unavailable) => {
            let mut resp = error_response(StatusCode::SERVICE_UNAVAILABLE);
            resp.headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from_static("5"));
            Err(Box::new(resp))
        }
        Err(Failure::Store) => {
            // Own counter: a store outage must not hide behind, or hide, auth failures.
            // No token id and no detail are logged.
            if sampled(&state.store_failures) {
                tracing::error!(?peer, "token store unavailable (sampled)");
            }
            Err(Box::new(error_response(StatusCode::INTERNAL_SERVER_ERROR)))
        }
    }
}

/// Step 2 of ADR 0009 section 6.1: with an `Authorization` header that is the only credential
/// considered (a malformed one is a `401`, there is no fallback to the cookie); without one, the
/// session cookie when the router has sessions, else nothing.
async fn identify<S: TokenStore>(
    state: &AuthState<S>,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<Caller, Refusal> {
    match &state.sessions {
        Some(sessions) if !headers.contains_key(AUTHORIZATION) => {
            sessions.authenticate(headers).await.map(Caller::Session)
        }
        _ => bearer(state, headers, peer)
            .await
            .map(|(role, id)| Caller::Token { role, id }),
    }
}

/// `405` with the `Allow` header.
fn not_allowed(allow: &str) -> Response {
    let mut resp = error_response(StatusCode::METHOD_NOT_ALLOWED);
    if let Ok(v) = HeaderValue::from_str(allow) {
        resp.headers_mut().insert(ALLOW, v);
    }
    resp
}

/// The one authentication layer (ADR 0009 section 6.1, SEC-10), in this order: a `Public` row
/// skips everything; the caller is authenticated (so an unknown path or a method that is not
/// listed is a `401` without a credential); the route is resolved from the table (`404`, `405`);
/// the role is checked; a cookie caller's `Sec-Fetch-Site`, `Origin` and CSRF header are checked,
/// a bearer caller's `Origin` when present; a session whose user must change the password is
/// refused unless the row is open to it, and a row that needs a fresh check gets it checked (ADR
/// 0020 sections 4 and 5); the handler runs last. A request the table does not
/// name is never forwarded.
pub(crate) async fn authorize<S>(
    State(state): State<Arc<AuthState<S>>>,
    mut req: Request,
    next: Next,
) -> Response
where
    S: TokenStore + Send + Sync + 'static,
{
    if state.open.contains(&req.uri().path()) {
        return next.run(req).await;
    }
    // The router's own match decides which row applies; a request it did not match is never
    // forwarded: `404` after authentication.
    let matched = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_owned());
    let resolved = matched
        .as_deref()
        .map(|m| resolve(state.table, req.method(), m));
    match &resolved {
        Some(Resolved::Row(r)) if r.access == Access::Public => return next.run(req).await,
        // A path whose every row is public (the health) shows nothing by refusing a method.
        Some(Resolved::MethodNotAllowed {
            allow,
            public: true,
        }) => return not_allowed(allow),
        _ => {}
    }
    // ADR 0007's `L` for the event socket: the credential lookup starts here.
    let lookup_start = LookupStart(tokio::time::Instant::now());
    let mut caller = match identify(&state, req.headers(), peer(&req)).await {
        Ok(c) => c,
        Err(refusal) => return *refusal,
    };
    let row = match resolved {
        Some(Resolved::Row(r)) => r,
        // The router matched a route the table has no row for: never "viewer by default".
        Some(Resolved::NoRow) => return error_response(StatusCode::FORBIDDEN),
        Some(Resolved::MethodNotAllowed { allow, .. }) => return not_allowed(&allow),
        None => return error_response(StatusCode::NOT_FOUND),
    };
    if !permits(
        row.access,
        caller.role(),
        matches!(caller, Caller::Session(_)),
    ) {
        return error_response(StatusCode::FORBIDDEN);
    }
    match (&mut caller, state.sessions.as_deref()) {
        (Caller::Session(authed), Some(sessions)) => {
            let unsafe_method = is_unsafe(req.method());
            let checks = CookieChecks {
                require_origin: unsafe_method || row.csrf == Csrf::OriginOnly,
                require_csrf: unsafe_method || row.csrf == Csrf::Always,
            };
            if let Err(refusal) = sessions.check_cookie(req.headers(), &authed.id, checks) {
                return *refusal;
            }
            if authed.user.must_change_password && row.while_must_change == WhileMustChange::Closed
            {
                return coded_response(StatusCode::FORBIDDEN, "password_change_required");
            }
            if row.fresh
                && let Err(refusal) = sessions.check_fresh(req.headers(), authed)
            {
                return *refusal;
            }
            if row.touches {
                sessions.touch(authed).await;
            }
        }
        (Caller::Token { .. }, Some(sessions)) => {
            if let Err(refusal) = sessions.check_origin(req.headers()) {
                return *refusal;
            }
        }
        // No session configuration means no `Origin` set to compare with.
        (Caller::Token { .. }, None) => {}
        // A session caller without a session service cannot be built; fail closed regardless.
        (Caller::Session(_), None) => return error_response(StatusCode::UNAUTHORIZED),
    }
    req.extensions_mut().insert(caller);
    req.extensions_mut().insert(lookup_start);
    next.run(req).await
}

/// True for the first of every [`LOG_FAILURE_EVERY`] events counted on `counter`.
fn sampled(counter: &AtomicU64) -> bool {
    counter
        .fetch_add(1, Ordering::Relaxed)
        .checked_rem(LOG_FAILURE_EVERY)
        == Some(0)
}

fn peer(req: &Request) -> Option<SocketAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
}

/// The production [`Revalidate`]: the token store and, when the router has sessions, the session
/// service. Both are asked through their authenticated share (`find_authenticated`): the socket
/// already authenticated, and an unauthenticated flood must not fail its periods (ADR 0007
/// section 9).
pub(crate) struct AuthRevalidator<S> {
    store: Arc<S>,
    sessions: Option<Arc<dyn SessionAuth>>,
}

impl<S> AuthRevalidator<S> {
    pub(crate) fn new(store: Arc<S>, sessions: Option<Arc<dyn SessionAuth>>) -> Self {
        Self { store, sessions }
    }
}

impl<S: TokenStore + Send + Sync + 'static> Revalidate for AuthRevalidator<S> {
    fn check(
        self: Arc<Self>,
        credential: Credential,
    ) -> BoxFuture<'static, Result<Verdict, CheckError>> {
        Box::pin(async move {
            match credential {
                Credential::Token(id) => {
                    // An id that is not even well formed names no token.
                    let Ok(id) = TokenId::parse(&id) else {
                        return Ok(Verdict::Revoked);
                    };
                    match self.store.find_authenticated(&id).await {
                        Ok(Some(record)) if !record.revoked => Ok(Verdict::Valid),
                        Ok(_) => Ok(Verdict::Revoked),
                        Err(TokenStoreError::Unavailable) => Err(CheckError::StoreBusy),
                        Err(_) => Err(CheckError::StoreFailed),
                    }
                }
                Credential::Session(id) => match &self.sessions {
                    Some(sessions) => sessions.revalidate(&id).await,
                    // A session socket without a session service cannot exist; fail closed.
                    None => Ok(Verdict::Revoked),
                },
            }
        })
    }
}

/// A token store that knows no token: the session routes' tests have bearer callers only to
/// refuse them.
#[cfg(test)]
pub(crate) struct NoTokens;

#[cfg(test)]
impl TokenStore for NoTokens {
    fn find(
        &self,
        _id: &wardenlens_core::token_store::TokenId,
    ) -> impl std::future::Future<
        Output = Result<Option<wardenlens_core::token_store::TokenRecord>, TokenStoreError>,
    > + Send {
        std::future::ready(Ok(None))
    }
}

/// `router` behind the layer with the real table and no tokens, for the session routes' tests.
#[cfg(test)]
pub(crate) fn layer_for_tests(
    router: axum::Router,
    sessions: Arc<dyn SessionAuth>,
) -> axum::Router {
    let state = Arc::new(AuthState::new(
        Arc::new(NoTokens),
        Some(sessions),
        crate::access::ROUTES,
        &[],
    ));
    router.layer(axum::middleware::from_fn_with_state(
        state,
        authorize::<NoTokens>,
    ))
}
