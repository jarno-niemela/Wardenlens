//! Adversarial tests of the one authentication layer (#293, ADR 0009 sections 3, 4 and 6)
//! through the public `router_with_sessions` and `router_with_sessions_unavailable`: method and
//! path spellings aimed at reaching a handler without the CSRF or Origin check, credential
//! confusion, Origin and CSRF edge cases, the absolute expiry boundary, revoked-session reuse,
//! the unauthenticated 401 being one shape for every path and method, the 503 exemption and the
//! trace output.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::struct_field_names,
    clippy::too_many_lines,
    reason = "test code"
)]
mod common;

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use argon2::password_hash::{PasswordHasher as _, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::{CONTENT_LENGTH, SET_COOKIE};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{CsrfKey, SessionConfig, SessionPorts, router_with_sessions};
use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, SessionStore, UserAdmin, UserStore,
};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::config::{AllowedOrigin, Environment};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord, SessionUse,
};
use wardenlens_core::storage::{StorageSnapshot, StorageStatus, StorageStatusError};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};

const T0: i64 = 1_700_000_000_000;
const ORIGIN_OK: &str = "https://nvr.example";
const PW: &str = "synthetic-pass-12";
const LAN: &str = "192.0.2.10:50000";
const COOKIE: &str = "__Host-wl_session";

// ---- ports ----------------------------------------------------------------------------------

#[derive(Default)]
struct Tokens(Mutex<HashMap<String, TokenRecord>>);

impl TokenStore for Tokens {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let out = self
            .0
            .lock()
            .map(|m| m.get(id.as_str()).cloned())
            .map_err(|_| TokenStoreError::Failed);
        std::future::ready(out)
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

#[derive(Default)]
struct Db {
    users: Vec<UserRecord>,
    sessions: Vec<SessionRecord>,
    flushes: usize,
}

#[derive(Clone, Default)]
struct Fake {
    db: Arc<Mutex<Db>>,
    fail_list: Arc<AtomicBool>,
    fail_insert: Arc<AtomicBool>,
}

impl Fake {
    fn with<R>(&self, f: impl FnOnce(&mut Db) -> R) -> R {
        f(&mut self.db.lock().unwrap())
    }
    fn add(&self, id: i64, name: &str, hash: &str, disabled: bool) {
        self.with(|d| {
            d.users.push(UserRecord {
                id: UserId::new(id).unwrap(),
                name: Username::parse(name).unwrap(),
                role: Role::Viewer,
                password_hash: PasswordHash::new(hash).unwrap(),
                disabled,
                created_at: UnixMs::new(T0).unwrap(),
                password_changed_at: UnixMs::new(T0).unwrap(),
                must_change_password: false,
                preferences: UiPreferences::default(),
            });
        });
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserStore for Fake {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        if self.fail_list.load(Ordering::SeqCst) {
            return Err(AuthStoreError::Unavailable);
        }
        Ok(self.with(|d| d.users.clone()))
    }
    async fn find(&self, id: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        Ok(self.with(|d| d.users.iter().find(|u| u.id == id).cloned()))
    }
    async fn set_preferences(
        &self,
        _: &SessionDigest,
        id: UserId,
        p: &UiPreferences,
        _: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(
            self.with(|d| match d.users.iter_mut().find(|u| u.id == id) {
                Some(u) => {
                    u.preferences = *p;
                    ChangeOutcome::Changed
                }
                None => ChangeOutcome::NotFound,
            }),
        )
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserAdmin for Fake {
    async fn add(
        &self,
        _: &wardenlens_core::user_change::Actor,
        _: &NewUser,
    ) -> Result<UserId, AddUserError> {
        Err(AddUserError::Full)
    }
    async fn change(
        &self,
        _: &wardenlens_core::user_change::Actor,
        _: &wardenlens_core::user_change::UserRef,
        _: &wardenlens_core::user_change::UserChange,
        _: UnixMs,
    ) -> Result<
        wardenlens_core::user_change::UserChangeOutcome,
        wardenlens_core::user_change::UserChangeError,
    > {
        Ok(wardenlens_core::user_change::UserChangeOutcome::NotFound)
    }
    async fn change_own_password(
        &self,
        _: &SessionDigest,
        _: &wardenlens_core::user_change::OwnPassword,
        _: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        Ok(InsertOutcome::UserChanged)
    }
    async fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(self.with(|d| {
            match d.users.iter_mut().find(|u| {
                u.name.as_str() == name.as_str() && u.password_hash.expose() == old.expose()
            }) {
                Some(u) => {
                    u.password_hash = new.clone();
                    ChangeOutcome::Changed
                }
                None => ChangeOutcome::NotFound,
            }
        }))
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl SessionStore for Fake {
    async fn find(&self, d: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        Ok(self.with(|db| db.sessions.iter().find(|s| s.digest.ct_eq(d)).cloned()))
    }
    async fn insert_for_login(
        &self,
        login: &LoginInsert,
        _: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        if self.fail_insert.load(Ordering::SeqCst) {
            return Err(AuthStoreError::Busy);
        }
        Ok(self.with(|d| {
            let ok = d.users.iter().any(|u| {
                u.id == login.session.user_id
                    && !u.disabled
                    && u.password_changed_at == login.expected_password_changed_at
            });
            if !ok {
                return InsertOutcome::UserChanged;
            }
            if let Some(r) = &login.revoke {
                d.sessions.retain(|s| !s.digest.ct_eq(r));
            }
            d.sessions.push(login.session.clone());
            InsertOutcome::Inserted
        }))
    }
    async fn delete(&self, d: &SessionDigest) -> Result<bool, AuthStoreError> {
        Ok(self.with(|db| {
            let before = db.sessions.len();
            db.sessions.retain(|s| !s.digest.ct_eq(d));
            before != db.sessions.len()
        }))
    }
    /// A real write-through: `last_seen` moves forward, never back.
    async fn flush_last_seen(&self, seen: &[SessionUse]) -> Result<(), AuthStoreError> {
        self.with(|db| {
            db.flushes = db.flushes.saturating_add(1);
            for usage in seen {
                for s in &mut db.sessions {
                    if s.digest.ct_eq(&usage.digest) && usage.at.as_i64() > s.last_seen.as_i64() {
                        s.touch(usage);
                    }
                }
            }
        });
        Ok(())
    }
    async fn count_active(
        &self,
        _: UnixMs,
    ) -> Result<Vec<(wardenlens_core::user::UserId, u32)>, AuthStoreError> {
        Ok(Vec::new())
    }
    async fn prune_expired(&self, _: UnixMs) -> Result<u64, AuthStoreError> {
        Ok(0)
    }
}

struct FakeClock(AtomicI64);

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

// ---- hashes ---------------------------------------------------------------------------------

/// A PHC string for `pw`, made with the crate directly (an independent oracle).
fn phc_with(pw: &str, m: u32, t: u32, p: u32, out: usize, salt: &[u8]) -> String {
    let params = Params::new(m, t, p, Some(out)).unwrap();
    let salt = SaltString::encode_b64(salt).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(pw.as_bytes(), &salt)
        .unwrap()
        .to_string()
}

fn current(pw: &str) -> String {
    phc_with(pw, 65_536, 3, 1, 32, &[7u8; 16])
}

// ---- harness --------------------------------------------------------------------------------

struct App {
    app: Router,
    fake: Fake,
    clock: Arc<FakeClock>,
    /// `Bearer wl_...` of a live viewer token.
    viewer_bearer: String,
}

fn config(limits: SessionLimits) -> SessionConfig {
    SessionConfig {
        limits,
        allowed_origins: vec![AllowedOrigin::parse_header(ORIGIN_OK).unwrap()],
        secure_origin: true,
        tls: true,
        environment: Environment::Production,
        ui_bundle: None,
        csrf_key: CsrfKey::from_bytes(&[9; 32]),
    }
}

fn app_with(limits: SessionLimits) -> App {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    fake.add(2, "bob", &current(PW), false);
    let tokens = Tokens::default();
    let token = Token::generate().unwrap();
    tokens.0.lock().unwrap().insert(
        token.id().as_str().to_owned(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: Role::Viewer,
        },
    );
    let viewer_bearer = format!("Bearer {}", token.expose());
    let clock = Arc::new(FakeClock(AtomicI64::new(T0)));
    let dyn_clock: Arc<dyn Clock + Send + Sync> = clock.clone();
    let app = router_with_sessions(
        Arc::new(tokens),
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
        SessionPorts {
            users: fake.clone(),
            sessions: fake.clone(),
            config: config(limits),
            clock: dyn_clock,
            ui: None,
        },
    )
    .unwrap();
    App {
        app,
        fake,
        clock,
        viewer_bearer,
    }
}

fn app() -> App {
    app_with(SessionLimits::DEFAULT)
}

impl App {
    fn advance_ms(&self, ms: i64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }
    fn set_ms(&self, at: i64) {
        self.clock.0.store(at, Ordering::SeqCst);
    }
    fn grid_max_of(&self, user: i64) -> u8 {
        self.fake.with(|d| {
            d.users
                .iter()
                .find(|u| u.id.get() == user)
                .unwrap()
                .preferences
                .grid_max()
        })
    }
}

struct Req {
    method: Method,
    uri: String,
    peer: String,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    length: Option<String>,
}

fn req(method: Method, uri: impl Into<String>) -> Req {
    Req {
        method,
        uri: uri.into(),
        peer: LAN.to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
        length: None,
    }
}

impl Req {
    fn h(mut self, k: &'static str, v: impl Into<String>) -> Self {
        self.headers.push((k, v.into()));
        self
    }
    fn raw(mut self, body: &[u8]) -> Self {
        self.body = body.to_vec();
        self.length = Some(body.len().to_string());
        self.h("content-type", "application/json")
    }
    fn build(self) -> Request<Body> {
        let mut b = Request::builder()
            .method(self.method)
            .uri(self.uri.as_str());
        for (k, v) in &self.headers {
            b = b.header(*k, v);
        }
        if let Some(n) = &self.length {
            b = b.header(CONTENT_LENGTH, n);
        }
        let mut r = b.body(Body::from(self.body)).unwrap();
        let addr: SocketAddr = self.peer.parse().unwrap();
        r.extensions_mut().insert(ConnectInfo(addr));
        r
    }
}

fn login(user: &str) -> Req {
    let body = serde_json::json!({ "username": user, "password": PW }).to_string();
    req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .raw(body.as_bytes())
}

async fn send_to(app: &Router, r: Req) -> Response<Body> {
    app.clone().oneshot(r.build()).await.unwrap()
}

async fn send(a: &App, r: Req) -> Response<Body> {
    send_to(&a.app, r).await
}

async fn body_of(resp: Response<Body>) -> String {
    String::from_utf8(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

fn set_cookies(h: &HeaderMap) -> Vec<String> {
    h.get_all(SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect()
}

fn clears(h: &HeaderMap) -> bool {
    set_cookies(h)
        .iter()
        .any(|c| c.starts_with(&format!("{COOKIE}=;")) && c.contains("Max-Age=0"))
}

#[derive(Clone)]
struct Session {
    id: String,
    csrf: String,
}

async fn log_in_as(a: &App, user: &str) -> Session {
    let resp = send(a, login(user)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let c = set_cookies(resp.headers()).remove(0);
    let id = c
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    Session {
        id,
        csrf: v["csrf_token"].as_str().unwrap().to_owned(),
    }
}

async fn log_in(a: &App) -> Session {
    log_in_as(a, "alice").await
}

fn cookie(s: &Session) -> String {
    format!("{COOKIE}={}", s.id)
}

/// A cookie `PUT` of the preferences with every check satisfied; `grid_max` 3.
fn good_put(s: &Session) -> Req {
    req(Method::PUT, PREFS)
        .h("cookie", cookie(s))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone())
        .raw(br#"{"grid_max":3}"#)
}

async fn error_code(resp: Response<Body>) -> String {
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    v["error"].as_str().unwrap_or_default().to_owned()
}

const PREFS: &str = "/api/v1/me/preferences";

// ---- method and path spellings never reach a handler past the checks --------------------------

/// Every spelling of "change the preferences" a matcher could disagree on, sent with a live
/// cookie and an allowed `Origin` but **no** CSRF header. None may change the preferences, and
/// none may answer `2xx`. The control at the end proves the oracle (`grid_max`) sees a change.
#[tokio::test]
async fn an_unsafe_request_spelled_differently_never_changes_state_without_the_csrf_header() {
    let a = app();
    let s = log_in(&a).await;
    let methods = [
        "PUT", "put", "Put", "PATCH", "POST", "PROPFIND", "MERGE", "OPTIONS", "TRACE",
    ];
    let uris = [
        PREFS.to_owned(),
        format!("{PREFS}/"),
        format!("{PREFS}?x=1"),
        format!("{PREFS}?"),
        "/api/v1/me//preferences".to_owned(),
        "/api/v1/me/./preferences".to_owned(),
        "/api/v1/me/x/../preferences".to_owned(),
        "/api/v1/me/%70references".to_owned(),
        "/api/v1/me/preferences%2F".to_owned(),
        "/api/v1/me/preferences;x".to_owned(),
        "/api/v1/ME/preferences".to_owned(),
        "/api/v1/./me/preferences".to_owned(),
        "/api//v1/me/preferences".to_owned(),
        "http://evil.example/api/v1/me/preferences".to_owned(),
        "https://nvr.example/api/v1/me/preferences".to_owned(),
    ];
    for m in methods {
        for u in &uris {
            let r = req(Method::from_bytes(m.as_bytes()).unwrap(), u.as_str())
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK)
                .h("x-http-method-override", "PUT")
                .raw(br#"{"grid_max":3}"#);
            let resp = send(&a, r).await;
            assert!(
                !resp.status().is_success(),
                "{m} {u} answered {} without a CSRF header",
                resp.status()
            );
            assert_eq!(a.grid_max_of(1), 8, "{m} {u} changed the preferences");
        }
    }
    let resp = send(&a, good_put(&s)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        a.grid_max_of(1),
        3,
        "the control must change the preferences"
    );
}

/// The same for logout: no spelling of `DELETE /api/v1/session` without the CSRF header ends
/// the session.
#[tokio::test]
async fn a_logout_spelled_differently_without_the_csrf_header_never_ends_the_session() {
    let a = app();
    let s = log_in(&a).await;
    let methods = ["DELETE", "delete", "Delete", "POST", "PURGE", "UNLINK"];
    let uris = [
        "/api/v1/session",
        "/api/v1/session/",
        "/api/v1/session?",
        "/api/v1//session",
        "/api/v1/%73ession",
        "http://evil.example/api/v1/session",
    ];
    for m in methods {
        for u in uris {
            let r = req(Method::from_bytes(m.as_bytes()).unwrap(), u)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK);
            let resp = send(&a, r).await;
            assert!(
                !resp.status().is_success(),
                "{m} {u} answered {}",
                resp.status()
            );
            let alive = send(
                &a,
                req(Method::GET, "/api/v1/session").h("cookie", cookie(&s)),
            )
            .await;
            assert_eq!(alive.status(), StatusCode::OK, "{m} {u} ended the session");
        }
    }
}

// ---- the unauthenticated answer is one shape for every path and method ------------------------

async fn shape(resp: Response<Body>) -> (StatusCode, Vec<(String, String)>, String) {
    let status = resp.status();
    let mut headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("?").to_owned()))
        .collect();
    headers.sort();
    (status, headers, body_of(resp).await)
}

/// Without a credential, a listed route, an unknown path, a listed path with an unlisted method
/// and a `HEAD` all answer the same bytes: nothing tells a caller without a credential which
/// routes exist (ADR 0004, ADR 0009 section 6.1). Also with a malformed cookie, a malformed
/// bearer, and an ended session (the same `401`, which keeps the cookie, ADR 0020 section 2).
#[tokio::test]
async fn every_unauthenticated_refusal_has_one_shape_whatever_the_path_or_method() {
    let a = app();
    let probes: Vec<(Method, &str)> = vec![
        (Method::GET, "/api/v1/cameras"),
        (Method::GET, "/api/v1/cameras/x"),
        (Method::GET, "/api/v1/cameras/x/y"),
        (Method::HEAD, "/api/v1/cameras"),
        (Method::POST, "/api/v1/cameras"),
        (Method::OPTIONS, "/api/v1/cameras"),
        (Method::GET, "/api/v1/nope"),
        (Method::HEAD, "/api/v1/nope"),
        (Method::DELETE, "/api/v1/nope"),
        (Method::GET, "/api/v1/session"),
        (Method::PUT, "/api/v1/session"),
        (Method::PATCH, "/api/v1/session"),
        (Method::OPTIONS, "/api/v1/session"),
        (Method::HEAD, "/api/v1/session"),
        (Method::POST, PREFS),
        (Method::DELETE, PREFS),
        (Method::HEAD, "/api/v1/recordings/x/file"),
        (Method::POST, "/api/v1/recordings/x/file"),
        (Method::GET, "/api/v1/openapi.json"),
        (Method::GET, "/api/"),
        (Method::GET, "/api/v2/health"),
        (Method::from_bytes(b"PROPFIND").unwrap(), "/api/v1/storage"),
    ];
    let shapes_with = |extra: Option<(&'static str, String)>| {
        let a = &a;
        let probes = probes.clone();
        async move {
            let mut out = Vec::new();
            for (m, u) in probes {
                let mut r = req(m.clone(), u);
                if let Some((k, v)) = &extra {
                    r = r.h(k, v.clone());
                }
                let mut sh = shape(send(a, r).await).await;
                if m == Method::HEAD {
                    // hyper never writes a HEAD body; compare the rest.
                    sh.2 = "{\"error\":\"unauthorized\"}".to_owned();
                }
                out.push((format!("{m} {u}"), sh));
            }
            out
        }
    };
    for extra in [
        None,
        Some(("cookie", format!("{COOKIE}=short"))),
        Some(("cookie", format!("{COOKIE}={}", "A".repeat(43)))),
    ] {
        let label = format!("{extra:?}");
        let shapes = shapes_with(extra).await;
        let (_, first) = &shapes[0];
        assert_eq!(first.0, StatusCode::UNAUTHORIZED, "{label}");
        assert!(
            !first.2.is_empty(),
            "{label}: the first probe is a GET with a body"
        );
        for (probe, s) in &shapes {
            assert_eq!(s, first, "{label}: {probe} differs from the first probe");
        }
    }
    // A malformed bearer: one shape too.
    let shapes = shapes_with(Some(("authorization", "Bearer nope".to_owned()))).await;
    let (_, first) = &shapes[0];
    assert_eq!(first.0, StatusCode::UNAUTHORIZED);
    for (probe, s) in &shapes {
        assert_eq!(s, first, "bearer: {probe} differs");
    }
}

/// The focused form of the defect above: a `401` for a listed path with an unlisted method must
/// not carry `Allow` (it names the path's methods to a caller without a credential, where an
/// unknown path's `401` has none). Every non-public path, with and without sessions.
#[tokio::test]
async fn an_unauthenticated_401_never_carries_an_allow_header() {
    let a = app();
    let paths = [
        "/api/v1/cameras",
        "/api/v1/cameras/x",
        "/api/v1/recordings",
        "/api/v1/recordings/x/file",
        "/api/v1/storage",
        "/api/v1/openapi.json",
        "/api/v1/session",
        PREFS,
    ];
    let mut leaks = Vec::new();
    for path in paths {
        for m in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ] {
            for cred in [
                None,
                Some(("authorization", "Bearer nope".to_owned())),
                Some(("cookie", format!("{COOKIE}={}", "A".repeat(43)))),
            ] {
                let mut r = req(m.clone(), path);
                if let Some((k, v)) = cred.clone() {
                    r = r.h(k, v);
                }
                let resp = send(&a, r).await;
                if resp.status() == StatusCode::UNAUTHORIZED
                    && let Some(allow) = resp.headers().get("allow")
                {
                    leaks.push(format!(
                        "{m} {path} {:?}: Allow {allow:?}",
                        cred.map(|c| c.0)
                    ));
                }
            }
        }
    }
    assert!(
        leaks.is_empty(),
        "401s that name the route's methods:\n{}",
        leaks.join("\n")
    );
}

// ---- revoked-session reuse --------------------------------------------------------------------

/// After logout the old cookie is `401` on every route and method, a replayed
/// logout included, and the old CSRF token does not work with a fresh session.
#[tokio::test]
async fn a_logged_out_session_is_dead_on_every_route_and_method() {
    let a = app();
    let s = log_in(&a).await;
    let out = send(
        &a,
        req(Method::DELETE, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone()),
    )
    .await;
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
    let replays = vec![
        req(Method::GET, "/api/v1/session"),
        req(Method::HEAD, "/api/v1/session"),
        req(Method::GET, PREFS),
        req(Method::GET, "/api/v1/cameras"),
        req(Method::GET, "/api/v1/nope"),
        req(Method::PATCH, PREFS),
        req(Method::DELETE, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone()),
    ];
    let replays = replays
        .into_iter()
        .map(|r| r.h("cookie", cookie(&s)))
        .chain([good_put(&s)]);
    for r in replays {
        let label = format!("{} {}", r.method, r.uri);
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{label}");
        assert!(!clears(resp.headers()), "{label} must keep the cookie");
    }
    assert_eq!(a.grid_max_of(1), 8);
    // A fresh login of the same user: the old CSRF token is not its token.
    let fresh = log_in(&a).await;
    assert_ne!(fresh.id, s.id);
    let mut r = good_put(&fresh);
    r.headers.retain(|(k, _)| *k != "x-wardenlens-csrf");
    let resp = send(&a, r.h("x-wardenlens-csrf", s.csrf.clone())).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(resp).await, "csrf_failed");
    assert_eq!(a.grid_max_of(1), 8);
}

/// A user disabled mid-session: the next request is `401`, also on an
/// unsafe request with every header right.
#[tokio::test]
async fn a_disabled_users_session_ends_on_the_next_request() {
    let a = app();
    let s = log_in(&a).await;
    a.fake.with(|d| d.users[0].disabled = true);
    for r in [
        req(Method::GET, "/api/v1/cameras").h("cookie", cookie(&s)),
        good_put(&s),
    ] {
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(!clears(resp.headers()));
    }
    assert_eq!(a.grid_max_of(1), 8);
}

// ---- expiry at the boundary and over time ------------------------------------------------------

/// The absolute limit ends a session that is in constant use, at the exact millisecond
/// (`now >= limit` is expired), and the bootstrap names that millisecond.
#[tokio::test]
async fn the_absolute_limit_ends_an_active_session_at_the_exact_millisecond() {
    let a = app_with(SessionLimits::new(600, 3600).unwrap());
    let s = log_in(&a).await;
    let limit = T0 + 3_600_000;
    let mut at = T0;
    while at + 500_000 < limit {
        at += 500_000;
        a.set_ms(at);
        let resp = send(
            &a,
            req(Method::GET, "/api/v1/session").h("cookie", cookie(&s)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "at +{}ms", at - T0);
        let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
        assert_eq!(v["absolute_expires_at_ms"].as_i64().unwrap(), limit);
    }
    a.set_ms(limit - 1);
    let resp = send(&a, good_put(&s)).await;
    assert_eq!(resp.status(), StatusCode::OK, "one millisecond before");
    a.set_ms(limit);
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/cameras").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "at the limit");
    assert!(!clears(resp.headers()));
    let mut put = good_put(&s);
    put.body = br#"{"grid_max":4}"#.to_vec();
    let resp = send(&a, put).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(a.grid_max_of(1), 3, "nothing changed after the limit");
    // A public row ignores the ended cookie: no 401, nothing cleared.
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/health").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(set_cookies(resp.headers()), Vec::<String>::new());
}

/// Over many idle periods of use every 59 s (under the 60 s write-through), the session never
/// idles out; once left alone for the idle limit it is ended, never later.
#[tokio::test]
async fn a_session_used_every_59_seconds_survives_many_idle_periods_and_then_idles_out() {
    let a = app_with(SessionLimits::new(600, 86_400).unwrap());
    let s = log_in(&a).await;
    let mut last = T0;
    for i in 0..60 {
        a.advance_ms(59_000);
        last += 59_000;
        let resp = send(
            &a,
            req(Method::GET, "/api/v1/storage").h("cookie", cookie(&s)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "request {i}");
    }
    a.set_ms(last + 600_000);
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/storage").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(!clears(resp.headers()));
}

// ---- credential confusion ----------------------------------------------------------------------

/// With an `Authorization` header the cookie is never looked at: an ended session beside a good
/// token is not cleared, a good cookie beside a bad or empty `Authorization` is a plain `401`
/// that does not clear the genuine cookie, and a token cannot act on the session routes for the
/// cookie beside it.
#[tokio::test]
async fn an_authorization_header_never_lets_the_cookie_beside_it_count_or_be_cleared() {
    let a = app_with(SessionLimits::new(600, 3600).unwrap());
    let s = log_in(&a).await;
    for auth in [
        "",
        "Basic Zm9vOmJhcg==",
        "Bearer",
        "bearer  ",
        "Bearer wl_x",
    ] {
        for r in [
            req(Method::GET, "/api/v1/cameras"),
            req(Method::GET, "/api/v1/session"),
            good_put(&s),
        ] {
            let label = format!("{auth:?} {} {}", r.method, r.uri);
            let resp = send(&a, r.h("cookie", cookie(&s)).h("authorization", auth)).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{label}");
            assert!(
                set_cookies(resp.headers()).is_empty(),
                "{label} touched the cookie"
            );
        }
    }
    // A token beside a live cookie: 403 on the session-only routes, the session untouched.
    for r in [
        good_put(&s),
        req(Method::DELETE, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone()),
    ] {
        let resp = send(&a, r.h("authorization", a.viewer_bearer.clone())).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(a.grid_max_of(1), 8);
    let alive = send(
        &a,
        req(Method::GET, "/api/v1/session").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(alive.status(), StatusCode::OK);
    // An ended session beside a good token: the token answers, the cookie is not cleared.
    a.set_ms(T0 + 3_600_000);
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/cameras")
            .h("cookie", cookie(&s))
            .h("authorization", a.viewer_bearer.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(set_cookies(resp.headers()), Vec::<String>::new());
}

/// The session id under any other cookie name is no credential (and is not cleared).
#[tokio::test]
async fn the_session_id_under_another_cookie_name_is_no_credential() {
    let a = app();
    let s = log_in(&a).await;
    for c in [
        format!("wl_session={}", s.id),
        format!("__Host-wl_staging_session={}", s.id),
        format!("__host-wl_session={}", s.id),
        format!("__Secure-wl_session={}", s.id),
        format!(" {COOKIE}={}", s.id),
        format!("{COOKIE} ={}", s.id),
        format!("{COOKIE}= {}", s.id),
        format!("{COOKIE}=\"{}\"", s.id),
        format!("{COOKIE}={};", s.id),
    ] {
        let resp = send(
            &a,
            req(Method::GET, "/api/v1/cameras").h("cookie", c.clone()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{c}");
        assert!(set_cookies(resp.headers()).is_empty(), "{c}");
    }
}

// ---- Origin and CSRF edge cases ----------------------------------------------------------------

fn put_with(s: &Session, drop: &[&str], add: &[(&'static str, String)]) -> Req {
    let mut r = good_put(s);
    r.headers.retain(|(k, _)| !drop.contains(k));
    for (k, v) in add {
        r = r.h(k, v.clone());
    }
    r
}

/// Origins a browser on another site could send, or that are not exactly one allowed origin, are
/// refused on an otherwise perfect cookie `PUT`; the spellings of the one allowed origin pass.
#[tokio::test]
async fn origin_edge_cases_on_a_cookie_put() {
    let a = app();
    let s = log_in(&a).await;
    let refused = [
        "https://nvr.example.evil",
        "https://evil.nvr.example",
        "https://nvr.example:8443",
        "https://nvr.example:0443x",
        "http://nvr.example",
        "http://nvr.example:443",
        "https://nvr.example/",
        "https://nvr.example/x",
        "https://user@nvr.example",
        "https://nvr.example.",
        "https://nvr.example:",
        "https://nvr.example?x",
        "https://nvr.example#",
        "wss://nvr.example",
        "null",
        "",
        " https://nvr.example",
        "https://nvr.example ",
        "https://xn--nvr-example",
        "https://[::1]",
        "https://nvr.example:65979",
        "https://nvr\u{0}.example",
    ];
    for o in refused {
        let Ok(r) = std::panic::catch_unwind(|| {
            put_with(&s, &["origin"], &[("origin", o.to_owned())]).build()
        }) else {
            continue; // not a representable header value
        };
        let resp = a.app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "Origin {o:?}");
        assert_eq!(a.grid_max_of(1), 8, "Origin {o:?}");
    }
    // Two Origin headers, even both allowed.
    let r = put_with(&s, &[], &[("origin", ORIGIN_OK.to_owned())]);
    let resp = send(&a, r).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "two Origin headers");
    // Sec-Fetch-Site values a browser sends for another site or port, or twice.
    for sfs in [
        vec!["same-site"],
        vec!["cross-site"],
        vec!["same-origin", "same-origin"],
        vec!["same-origin", "cross-site"],
        vec!["same-origin, cross-site"],
        vec![""],
    ] {
        let mut r = good_put(&s);
        for v in &sfs {
            r = r.h("sec-fetch-site", (*v).to_owned());
        }
        let resp = send(&a, r).await;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "Sec-Fetch-Site {sfs:?}"
        );
    }
    assert_eq!(a.grid_max_of(1), 8);
    for o in [
        "https://NVR.Example",
        "https://nvr.example:443",
        "HTTPS://nvr.example",
    ] {
        let resp = send(&a, put_with(&s, &["origin"], &[("origin", o.to_owned())])).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "Origin {o:?} is the allowed origin"
        );
    }
    let resp = send(
        &a,
        put_with(&s, &[], &[("sec-fetch-site", "none".to_owned())]),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "Sec-Fetch-Site none");
}

/// CSRF header values that are not exactly this session's token are refused.
#[tokio::test]
async fn csrf_edge_cases_on_a_cookie_put() {
    let a = app();
    let s = log_in(&a).await;
    let other = log_in_as(&a, "bob").await;
    let second_of_alice = log_in(&a).await;
    let t = s.csrf.clone();
    let mut flipped = t.clone().into_bytes();
    flipped[42] = if flipped[42] == b'A' { b'B' } else { b'A' };
    let wrong: Vec<String> = vec![
        other.csrf.clone(),
        second_of_alice.csrf.clone(),
        String::from_utf8(flipped).unwrap(),
        format!("{t}="),
        format!("{t} "),
        format!(" {t}"),
        format!("{t}A"),
        t[..42].to_owned(),
        t.to_uppercase(),
        t.to_lowercase(),
        t.replace('-', "+").replace('_', "/"),
        s.id.clone(),
        String::new(),
    ];
    for w in wrong {
        if w == t {
            continue;
        }
        let Ok(r) = std::panic::catch_unwind(|| {
            put_with(
                &s,
                &["x-wardenlens-csrf"],
                &[("x-wardenlens-csrf", w.clone())],
            )
            .build()
        }) else {
            continue;
        };
        let resp = a.app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "CSRF {w:?}");
        assert_eq!(error_code(resp).await, "csrf_failed", "CSRF {w:?}");
    }
    // The right token twice, in the query, or in a cookie is not the header.
    let resp = send(&a, put_with(&s, &[], &[("x-wardenlens-csrf", t.clone())])).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "two CSRF headers");
    let mut r = put_with(&s, &["x-wardenlens-csrf"], &[]);
    r.uri = format!("{PREFS}?x-wardenlens-csrf={t}&csrf={t}");
    assert_eq!(send(&a, r).await.status(), StatusCode::FORBIDDEN, "query");
    let r = put_with(
        &s,
        &["x-wardenlens-csrf", "cookie"],
        &[("cookie", format!("{}; x-wardenlens-csrf={t}", cookie(&s)))],
    );
    assert_eq!(send(&a, r).await.status(), StatusCode::FORBIDDEN, "cookie");
    assert_eq!(a.grid_max_of(1), 8);
    assert_eq!(a.grid_max_of(2), 8);
}

// ---- the 503 exemption of a service without its CSRF key ---------------------------------------

/// The exemption is the two exact paths: every method there is the `503` whatever the
/// credential, while a neighbouring spelling is a normal unknown path (`401` without a
/// credential, `404` with a token), and a cookie is no credential anywhere.
#[tokio::test]
async fn the_unavailable_exemption_is_exactly_the_two_paths() {
    let tokens = Tokens::default();
    let token = Token::generate().unwrap();
    tokens.0.lock().unwrap().insert(
        token.id().as_str().to_owned(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: Role::Viewer,
        },
    );
    let bearer = format!("Bearer {}", token.expose());
    let app = wardenlens_api::router_with_sessions_unavailable(
        Arc::new(tokens),
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
        None,
    );
    let fake_cookie = format!("{COOKIE}={}", "A".repeat(43));
    for path in ["/api/v1/session", PREFS] {
        for m in [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
        ] {
            for cred in [
                None,
                Some(("authorization", bearer.clone())),
                Some(("cookie", fake_cookie.clone())),
            ] {
                let mut r = req(m.clone(), path);
                if let Some((k, v)) = cred.clone() {
                    r = r.h(k, v);
                }
                let resp = send_to(&app, r).await;
                assert_eq!(
                    resp.status(),
                    StatusCode::SERVICE_UNAVAILABLE,
                    "{m} {path} {cred:?}"
                );
            }
        }
    }
    for path in [
        "/api/v1/session/",
        "/api/v1/session/x",
        "/api/v1//session",
        "/api/v1/me/preferences/",
        "/api/v1/me/preferences/x",
        "/api/v1/me",
        "/api/v1/sessions",
    ] {
        let resp = send_to(&app, req(Method::GET, path)).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{path} without a credential"
        );
        let resp = send_to(
            &app,
            req(Method::GET, path).h("cookie", fake_cookie.clone()),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{path} with a cookie"
        );
        let resp = send_to(
            &app,
            req(Method::GET, path).h("authorization", bearer.clone()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path} with a token");
    }
    let resp = send_to(
        &app,
        req(Method::GET, "/api/v1/cameras").h("cookie", fake_cookie),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = send_to(
        &app,
        req(Method::GET, "/api/v1/cameras").h("authorization", bearer),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

// ---- trace output ------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture() -> &'static Captured {
    static CAPTURE: std::sync::OnceLock<Captured> = std::sync::OnceLock::new();
    CAPTURE.get_or_init(|| {
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();
        captured
    })
}

/// At `TRACE`, across a login, every cookie route, refusals (wrong CSRF, foreign Origin, ended
/// session, cookie beside a bearer, a `Cookie2` echo) and a logout, neither the session id, the
/// CSRF token nor the cookie pair is ever written.
#[tokio::test]
async fn no_session_id_or_csrf_token_reaches_trace_output_on_any_path() {
    let captured = capture();
    let a = app();
    let s = log_in(&a).await;
    let reqs = vec![
        req(Method::GET, "/api/v1/session").h("cookie", cookie(&s)),
        req(Method::HEAD, "/api/v1/session").h("cookie", cookie(&s)),
        req(Method::GET, PREFS).h("cookie", cookie(&s)),
        good_put(&s),
        put_with(
            &s,
            &["x-wardenlens-csrf"],
            &[("x-wardenlens-csrf", "x".repeat(43))],
        ),
        put_with(&s, &[], &[("x-wardenlens-csrf", s.csrf.clone())]),
        put_with(
            &s,
            &["origin"],
            &[("origin", "https://evil.example".to_owned())],
        ),
        req(Method::GET, "/api/v1/cameras")
            .h("cookie", cookie(&s))
            .h("authorization", "Bearer nope"),
        req(Method::GET, "/api/v1/nope").h("cookie", cookie(&s)),
        req(Method::GET, "/api/v1/cameras")
            .h("cookie", cookie(&s))
            .h("cookie2", cookie(&s)),
        req(Method::DELETE, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone()),
        req(Method::GET, "/api/v1/cameras").h("cookie", cookie(&s)),
    ];
    for r in reqs {
        let _ = body_of(send(&a, r).await).await;
    }
    let out = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(
        out.contains("started processing request"),
        "nothing was captured"
    );
    assert!(!out.contains(&s.id), "the session id was logged");
    assert!(!out.contains(&s.csrf), "the CSRF token was logged");
    assert!(!out.contains("wl_session="), "a cookie pair was logged");
}
