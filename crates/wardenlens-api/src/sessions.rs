//! Login, logout, the session bootstrap and the preferences routes (ADR 0009 sections 2 to 6).
//!
//! # What this module is, and what it is not yet
//!
//! #292 adds the codecs (`password`, `session_codec`) and these five routes over the
//! [`UserStore`] and [`SessionStore`] ports. The one authentication layer of ADR 0009 section 6.1
//! (the in-memory snapshot, the route table, the Origin/CSRF checks for every route, the
//! `last_seen` flusher) is #293; until it lands these routes authenticate themselves, in
//! [`session`], and the login reads its user by scanning [`UserStore::list`] (at most 64 rows)
//! instead of the snapshot. The login admission (8 slots and one login per peer key before the
//! body is read, the `LoginAdmission` drop guard that charges a login that never reached a
//! verification, and the reservation's drop-release) is in [`admission`]; the timed lock and the
//! 0.5 s busy timeout that bound every store step are in the wiring crate (`SharedIndex`, #446).
//! Still deferred: the stale-snapshot `503` (#293).

mod admission;
mod confirm;
mod fresh;
mod job;
mod login;
mod prefs;
mod session;
mod users;

pub(crate) use fresh::FRESH_HEADER;
pub(crate) use session::Authed;

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::http::header::{CACHE_CONTROL, RETRY_AFTER, SET_COOKIE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse as _, Response};
use ring::hmac;
use serde::Serialize;
use tokio::sync::Semaphore;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use wardenlens_core::auth_store::{SessionStore, UserAdmin, UserStore};
use wardenlens_core::config::{AllowedOrigin, Environment};
use wardenlens_core::session::{MAX_SESSION_LIMIT_SECS, SessionId, SessionLimits, SessionRecord};
use wardenlens_core::throttle::Throttle;
use wardenlens_core::time::{Clock, UnixMs};
use wardenlens_core::user::UserRecord;

use crate::auth::SessionAuth;
use crate::error::{coded_response, error_response};
use crate::password::PasswordCodec;
use crate::session_codec::{CsrfKey, clearing_cookie, cookie_name, csrf_token, set_cookie};

/// Largest accepted login body, bytes (ADR 0009 section 5.1).
pub(crate) const MAX_LOGIN_BODY: usize = 4096;
/// Largest body of a change to a user or to the own password, bytes (ADR 0020 section 4).
const MAX_CHANGE_BODY: usize = 1024;
/// Time allowed for the login body after the head.
pub(crate) const BODY_DEADLINE: Duration = Duration::from_secs(2);
/// Units of the hash semaphore: 2 x 64 MiB (ADR 0009 section 2.4).
const HASH_UNITS: usize = 2;
/// Logins that may wait beyond the units.
const MAX_HASH_WAITERS: usize = 4;
/// Longest wait for hash units.
const HASH_WAIT: Duration = Duration::from_secs(2);
/// Backstop of one store step: the login's user read, the rehash and the session insert.
///
/// The bound itself is in the adapter: against the real index (`SharedIndex` in the wiring
/// crate, #446) each step runs on the blocking pool behind the timed lock (2 s) and the scoped
/// 0.5 s busy timeout, so it answers (`Busy`) by itself at 2.5 s plus the disk time of the write.
/// This `timeout` is 3 s, **above** that bound, so it never preempts the adapter's own typed
/// answer; it only bounds a port that does not bound itself (a test fake, a future adapter).
/// Arithmetic: the job proper is at most `L + h + 2 x STORE_STEP` = 0.95 + 0.16 + 6 = 7.1 s with
/// this backstop on both steps (6.1 s with the adapter's 2.5 s), under [`JOB_DEADLINE`] by 2.9 s
/// (3.9 s with the adapter): the 3 s margin the ADR asks for holds for the adapter's bound, and
/// a port that stalls to this backstop still ends the job before the request's answer is due.
pub(crate) const STORE_STEP: Duration = Duration::from_secs(3);
/// How long the request future waits for the job after the spawn (restated in the PR notes).
pub(crate) const JOB_DEADLINE: Duration = Duration::from_secs(10);
/// One in this many failures and refusals is logged.
const LOG_EVERY: u64 = 64;
/// A use is written through at most this often per session (ms).
const LAST_SEEN_WRITE_MS: i64 = 60_000;

/// What the session routes need from the user port: reading users and preferences
/// ([`UserStore`]) and changing them ([`UserAdmin`]). Implemented for every type that has both.
pub trait SessionUsers: UserStore + UserAdmin {}

impl<T: UserStore + UserAdmin> SessionUsers for T {}

/// What the session routes need from the configuration and the listener.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Idle and absolute session limits.
    pub limits: SessionLimits,
    /// The allowed `Origin` set of ADR 0009 section 4.2, built at start-up by the wiring from the
    /// listeners and `api.allowed_origins`.
    pub allowed_origins: Vec<AllowedOrigin>,
    /// `Config::secure_origin()`: decides the `__Host-` cookie name and the `Secure` attribute.
    pub secure_origin: bool,
    /// The listener serves TLS. When it does not, a login from a non-loopback peer is refused.
    pub tls: bool,
    /// `service.environment`: the bootstrap field and the cookie name.
    pub environment: Environment,
    /// The 16-hex UI bundle id, or `None` when no UI bundle is loaded.
    pub ui_bundle: Option<String>,
    /// The per-install CSRF key.
    pub csrf_key: CsrfKey,
}

/// The shared state of the session routes.
pub(crate) struct SessionService<U, S> {
    pub(crate) users: U,
    pub(crate) sessions: S,
    pub(crate) cfg: SessionConfig,
    pub(crate) clock: Arc<dyn Clock + Send + Sync>,
    pub(crate) codec: Arc<PasswordCodec>,
    throttle: Mutex<Throttle>,
    admissions: admission::Admissions,
    /// The tokens of the fresh checks, in memory only.
    fresh: fresh::FreshTokens,
    units: Arc<Semaphore>,
    waiting: AtomicUsize,
    log_key: hmac::Key,
    cookie: &'static str,
    failures_seen: AtomicU64,
    refusals_seen: AtomicU64,
    refused_origins_seen: AtomicU64,
    early_refusals_seen: AtomicU64,
    flush_failures_seen: AtomicU64,
}

/// Why the service could not be made. Each variant names the observed cause (ERR-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSetupError {
    /// The OS random source failed.
    Random,
    /// The Argon2 hasher could not make the start-up dummy hash.
    Hasher,
}

impl std::fmt::Display for SessionSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Random => "the random source failed at start-up",
            Self::Hasher => "the password hasher failed at start-up",
        })
    }
}

impl std::error::Error for SessionSetupError {}

impl<U, S> SessionService<U, S> {
    pub(crate) fn new(
        users: U,
        sessions: S,
        cfg: SessionConfig,
        clock: Arc<dyn Clock + Send + Sync>,
        codec: Arc<PasswordCodec>,
    ) -> Result<Self, SessionSetupError> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|_| SessionSetupError::Random)?;
        let staging = matches!(cfg.environment, Environment::Staging);
        Ok(Self {
            cookie: cookie_name(cfg.secure_origin, staging),
            users,
            sessions,
            cfg,
            clock,
            codec,
            throttle: Mutex::new(Throttle::new()),
            admissions: admission::Admissions::default(),
            fresh: fresh::FreshTokens::default(),
            units: Arc::new(Semaphore::new(HASH_UNITS)),
            waiting: AtomicUsize::new(0),
            log_key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            failures_seen: AtomicU64::new(0),
            refusals_seen: AtomicU64::new(0),
            refused_origins_seen: AtomicU64::new(0),
            early_refusals_seen: AtomicU64::new(0),
            flush_failures_seen: AtomicU64::new(0),
        })
    }

    /// The throttle; a poisoned lock is still usable (every operation leaves it consistent).
    pub(crate) fn throttle(&self) -> MutexGuard<'_, Throttle> {
        self.throttle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The first 8 hex digits of `HMAC-SHA256(random per-start key, name)`: what a log line says
    /// about a username (ADR 0009 section 5.3), never the name.
    pub(crate) fn name_digest(&self, name: &str) -> String {
        let tag = hmac::sign(&self.log_key, name.as_bytes());
        let mut out = String::with_capacity(8);
        for b in tag.as_ref().iter().take(4) {
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    /// True for the first of every [`LOG_EVERY`] failures.
    pub(crate) fn sample_failure(&self) -> bool {
        sampled(&self.failures_seen)
    }

    /// True for the first of every [`LOG_EVERY`] refusals.
    pub(crate) fn sample_flush_failure(&self) -> bool {
        sampled(&self.flush_failures_seen)
    }

    /// True for the first of every [`LOG_EVERY`] refusals.
    pub(crate) fn sample_refusal(&self) -> bool {
        sampled(&self.refusals_seen)
    }

    /// True for the first of every [`LOG_EVERY`] logins refused for their origin. A count of its own: refused origins must
    /// not hide failed logins, nor any other refusal the refused origins (#919).
    pub(crate) fn sample_refused_origin(&self) -> bool {
        sampled(&self.refused_origins_seen)
    }

    /// True for the first of every [`LOG_EVERY`] logins refused before the password check for another reason.
    pub(crate) fn sample_early_refusal(&self) -> bool {
        sampled(&self.early_refusals_seen)
    }

    pub(crate) fn clearing(&self) -> String {
        clearing_cookie(self.cookie, self.cfg.secure_origin)
    }
}

fn sampled(counter: &AtomicU64) -> bool {
    counter
        .fetch_add(1, Ordering::Relaxed)
        .checked_rem(LOG_EVERY)
        == Some(0)
}

/// The user part of the bootstrap body.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct BootstrapUser {
    name: String,
    /// `admin` or `viewer`.
    role: &'static str,
}

/// The body of `POST` and `GET /api/v1/session` and of `POST /api/v1/me/password` (ADR 0009 section
/// 6.4).
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct Bootstrap {
    user: BootstrapUser,
    /// 43 characters; send it as `X-Wardenlens-Csrf` on every request.
    csrf_token: String,
    /// `production` or `staging`.
    environment: &'static str,
    /// The 16-hex UI bundle id, or `null`.
    ui_bundle: Option<String>,
    /// When the session ends unless it is used before, Unix milliseconds.
    idle_expires_at_ms: i64,
    /// When the session ends whatever happens, Unix milliseconds. Without an absolute limit it
    /// repeats `idle_expires_at_ms`.
    absolute_expires_at_ms: i64,
    /// The password was generated for the user: until they change it (`POST /api/v1/me/password`),
    /// nearly every other route answers `403 password_change_required`.
    must_change_password: bool,
    /// A login and an own password change count as a fresh check. `GET /api/v1/session` never has
    /// this field: a copied cookie must not be enough.
    #[serde(skip_serializing_if = "Option::is_none")]
    fresh: Option<fresh::FreshCheck>,
}

impl<U, S> SessionService<U, S> {
    pub(crate) fn bootstrap(
        &self,
        user: &UserRecord,
        id: &SessionId,
        record: &SessionRecord,
    ) -> Bootstrap {
        let ends_at = record.expires_at.as_i64();
        Bootstrap {
            user: BootstrapUser {
                name: user.name.as_str().to_owned(),
                role: user.role.as_str(),
            },
            csrf_token: csrf_token(&self.cfg.csrf_key, id),
            environment: match self.cfg.environment {
                Environment::Staging => "staging",
                _ => "production",
            },
            ui_bundle: self.cfg.ui_bundle.clone(),
            idle_expires_at_ms: ends_at,
            absolute_expires_at_ms: self
                .cfg
                .limits
                .absolute_end_ms(record.created_at)
                .unwrap_or(ends_at),
            must_change_password: user.must_change_password,
            fresh: None,
        }
    }

    /// The cookie of a session at `now`, sent by the login and by `GET /api/v1/session`. Its
    /// `Max-Age` is the seconds left to the absolute limit, at most
    /// [`MAX_SESSION_LIMIT_SECS`], which is also the value without that limit (ADR 0020
    /// section 1).
    pub(crate) fn session_cookie(
        &self,
        id: &SessionId,
        record: &SessionRecord,
        now: UnixMs,
    ) -> String {
        let left = self.cfg.limits.absolute_end_ms(record.created_at).map_or(
            MAX_SESSION_LIMIT_SECS,
            |end| {
                let ms = end.saturating_sub(now.as_i64()).max(0);
                u64::try_from(ms.saturating_add(999) / 1000).unwrap_or(0)
            },
        );
        let secs = left.min(MAX_SESSION_LIMIT_SECS);
        set_cookie(self.cookie, self.cfg.secure_origin, id, secs)
    }
}

/// The `200` carrying the bootstrap, with the session cookie if there is one to send.
pub(crate) fn bootstrap_response(body: Bootstrap, cookie: Option<String>) -> Response {
    let mut resp = Json(body).into_response();
    no_store(&mut resp);
    if let Some(c) = cookie.and_then(|c| HeaderValue::from_str(&c).ok()) {
        resp.headers_mut().append(SET_COOKIE, c);
    }
    resp
}

/// Whether the request has exactly one `Content-Type` header and it is `application/json`
/// (parameters such as `charset` are allowed).
pub(crate) fn is_json(headers: &HeaderMap) -> bool {
    let mut it = headers.get_all(axum::http::header::CONTENT_TYPE).iter();
    let (Some(v), None) = (it.next(), it.next()) else {
        return false;
    };
    let Ok(text) = v.to_str() else {
        return false;
    };
    let essence = text.split(';').next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case("application/json")
}

/// A request body that is a JSON object of the shape of `T`. serde would also read an array as a
/// struct.
fn parse_object<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let object = bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{');
    object.then(|| serde_json::from_slice(bytes).ok()).flatten()
}

/// The status of a failed bounded body read: `413` only when the length limit was the cause
/// (a `LengthLimitError` somewhere in the error's chain), `400` for any other read failure (a
/// reset or a broken stream is not "too large").
pub(crate) fn read_failure(e: &axum::Error) -> StatusCode {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(c) = cause {
        if c.is::<http_body_util::LengthLimitError>() {
            return StatusCode::PAYLOAD_TOO_LARGE;
        }
        cause = c.source();
    }
    StatusCode::BAD_REQUEST
}

/// Maps a start-up failure of the password codec to the setup error that names its cause.
pub(crate) fn setup_error(e: crate::password::PasswordError) -> SessionSetupError {
    match e {
        crate::password::PasswordError::Random => SessionSetupError::Random,
        _ => SessionSetupError::Hasher,
    }
}

/// An early refusal. Boxed so that a `Result` carrying one stays small.
pub(crate) type Refusal = Box<Response>;

/// `Cache-Control: no-store` (a bootstrap carries a CSRF token).
pub(crate) fn no_store(resp: &mut Response) {
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

/// A `401`. It never clears the cookie (ADR 0020 section 2).
pub(crate) fn unauthorized() -> Response {
    let mut resp = error_response(StatusCode::UNAUTHORIZED);
    resp.headers_mut()
        .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    no_store(&mut resp);
    resp
}

/// `503 unavailable` with `Retry-After: 5`.
pub(crate) fn unavailable() -> Response {
    let mut resp = error_response(StatusCode::SERVICE_UNAVAILABLE);
    resp.headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static("5"));
    resp
}

/// `429 too_many_attempts` with the scope's `Retry-After`.
pub(crate) fn too_many(retry_after_secs: u32) -> Response {
    let mut resp = coded_response(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts");
    if let Ok(v) = HeaderValue::from_str(&retry_after_secs.to_string()) {
        resp.headers_mut().insert(RETRY_AFTER, v);
    }
    resp
}

/// Every `Origin` header value, if there is exactly one.
pub(crate) fn single_origin(headers: &HeaderMap) -> Option<&str> {
    let mut it = headers.get_all(axum::http::header::ORIGIN).iter();
    let v = it.next()?;
    if it.next().is_some() {
        return None;
    }
    v.to_str().ok()
}

impl<U, S> SessionService<U, S> {
    /// Whether the request carries exactly one `Origin` that is in the allowed set.
    pub(crate) fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        single_origin(headers)
            .and_then(|o| AllowedOrigin::parse_header(o).ok())
            .is_some_and(|o| self.cfg.allowed_origins.contains(&o))
    }
}

/// The session side of a router: the real routes with the authenticator the layer uses for the
/// cookie, or the `503` stand-ins.
pub(crate) enum Sessions {
    /// Login, logout, bootstrap and preferences, and what authenticates a cookie for them.
    Live {
        routes: OpenApiRouter,
        auth: Arc<dyn SessionAuth>,
    },
    /// Every session and preferences path answers `503`; outside the authentication layer.
    Unavailable(OpenApiRouter),
}

/// The session routes of a service that could not load its CSRF key (#447, ADR 0009 section 3.2):
/// every method on the session and preferences paths answers `503` with the fixed `unavailable`
/// code, whatever the request carries, so no credential is read, compared or stored. The routes
/// are public like the real ones (they authenticate themselves), so the answer needs no token
/// and says nothing about users. The layer lets [`UNAVAILABLE_PATHS`] by for every method: it
/// would answer `401` to a request without a credential before the `503`.
pub(crate) fn unavailable_routes() -> Sessions {
    use axum::routing::any;
    let [session, prefs] = UNAVAILABLE_PATHS;
    Sessions::Unavailable(
        OpenApiRouter::new()
            .route(session, any(refuse_unavailable))
            .route(prefs, any(refuse_unavailable)),
    )
}

/// The paths of [`unavailable_routes`].
pub(crate) const UNAVAILABLE_PATHS: [&str; 2] = ["/api/v1/session", "/api/v1/me/preferences"];

/// `503` without `Retry-After` (a damaged key stays damaged until an operator acts and the
/// service restarts, so a client must not poll) and marked [`ExpectedFailure`]: the one `error`
/// line was logged at start-up, so a request does not log another.
async fn refuse_unavailable() -> Response {
    let mut resp = error_response(StatusCode::SERVICE_UNAVAILABLE);
    resp.extensions_mut().insert(crate::trace::ExpectedFailure);
    resp
}

/// Builds the documented route fragment for the session routes.
pub(crate) fn routes<U, S>(service: SessionService<U, S>) -> Sessions
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    routes_shared(Arc::new(service))
}

/// [`routes`] over a service the caller keeps a handle to (tests inspect the throttle).
pub(crate) fn routes_shared<U, S>(service: Arc<SessionService<U, S>>) -> Sessions
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let (routes, auth) = routes_parts(service);
    Sessions::Live { routes, auth }
}

/// The route fragment and the authenticator of one service.
pub(crate) fn routes_parts<U, S>(
    service: Arc<SessionService<U, S>>,
) -> (OpenApiRouter, Arc<dyn SessionAuth>)
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let auth: Arc<dyn SessionAuth> = service.clone();
    let routes = OpenApiRouter::<Arc<SessionService<U, S>>>::new()
        .routes(routes!(login::login, session::get_session, session::logout))
        .routes(routes!(prefs::get_preferences, prefs::put_preferences))
        .routes(routes!(confirm::verify_session))
        .routes(routes!(confirm::change_own_password))
        .routes(routes!(users::my_keys))
        .routes(routes!(users::my_passkeys))
        .routes(routes!(users::list_users, users::add_user))
        .routes(routes!(users::change_user, users::delete_user))
        .routes(routes!(users::user_access))
        .routes(routes!(users::reset_password))
        .with_state(service);
    (routes, auth)
}

#[cfg(test)]
mod tests;
