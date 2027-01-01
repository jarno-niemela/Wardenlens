//! Round-3 adversarial tests of the one authentication layer (#293, ADR 0009 sections 4 and 6)
//! through the public routers: one 401 shape for every failed credential, token revocation,
//! CSRF tokens never crossing sessions or headers, session-only rows against admin tokens,
//! Authorization length boundaries, a listed path with an unlisted method never forwarded,
//! token-store outages, and the 503 stand-in router.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::struct_field_names,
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
    tokens: Arc<Tokens>,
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
    let tokens = Arc::new(Tokens::default());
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
        tokens.clone(),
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
        tokens,
    }
}

fn app() -> App {
    app_with(SessionLimits::DEFAULT)
}

impl App {
    fn advance_ms(&self, ms: i64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }
    #[expect(dead_code, reason = "shared harness")]
    fn set_ms(&self, at: i64) {
        self.clock.0.store(at, Ordering::SeqCst);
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

#[expect(dead_code, reason = "shared harness")]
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

async fn error_code(resp: Response<Body>) -> String {
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    v["error"].as_str().unwrap_or_default().to_owned()
}

const PREFS: &str = "/api/v1/me/preferences";

// ---- round 3 helpers ------------------------------------------------------------------------------

impl App {
    /// Adds a token of `role` and returns its `Bearer ...` value.
    fn add_token(&self, role: Role) -> (String, String) {
        let token = Token::generate().unwrap();
        let id = token.id().as_str().to_owned();
        self.tokens.0.lock().unwrap().insert(
            id.clone(),
            TokenRecord {
                digest: token.secret().digest(),
                revoked: false,
                role,
            },
        );
        (format!("Bearer {}", token.expose()), id)
    }
    fn revoke(&self, id: &str) {
        self.tokens.0.lock().unwrap().get_mut(id).unwrap().revoked = true;
    }
    fn grid_max(&self, user: i64) -> u8 {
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

/// Status, sorted headers and body of a response.
type Shape = (StatusCode, Vec<(String, String)>, String);

async fn shape(resp: Response<Body>) -> Shape {
    let status = resp.status();
    let mut headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("?").to_owned()))
        .collect();
    headers.sort();
    (status, headers, body_of(resp).await)
}

fn put_prefs(s: &Session, grid: u8) -> Req {
    req(Method::PUT, PREFS)
        .h("cookie", cookie(s))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone())
        .raw(format!(r#"{{"grid_max":{grid}}}"#).as_bytes())
}

async fn alive(a: &App, s: &Session) -> bool {
    send(
        a,
        req(Method::GET, "/api/v1/storage").h("cookie", cookie(s)),
    )
    .await
    .status()
        == StatusCode::OK
}

// ---- credential confusion -------------------------------------------------------------------------

/// Every failed credential that is not a well-formed session id gets the one `401`: no
/// credential, a malformed cookie, a cookie under another name, another scheme, a malformed,
/// unknown, revoked or over-long bearer token, and a bad `Authorization` beside a live cookie.
/// None tells a path, a method or the kind of failure apart (ADR 0004: empty-detail `401`).
#[tokio::test]
async fn every_failed_credential_has_the_one_401_shape_on_every_path() {
    let a = app();
    let s = log_in(&a).await;
    let (revoked, revoked_id) = a.add_token(Role::Admin);
    a.revoke(&revoked_id);
    let unknown = format!("Bearer {}", Token::generate().unwrap().expose());
    let long = format!("{}{}", a.viewer_bearer, " ".repeat(200));
    let creds: Vec<(&str, Vec<(&'static str, String)>)> = vec![
        ("none", vec![]),
        ("short cookie", vec![("cookie", format!("{COOKIE}=short"))]),
        (
            "other cookie name",
            vec![("cookie", format!("__Host-wl_sessions={}", s.id))],
        ),
        (
            "basic",
            vec![("authorization", "Basic YWxpY2U6eA==".into())],
        ),
        (
            "bearer garbage",
            vec![("authorization", "Bearer wl_x".into())],
        ),
        ("bearer empty", vec![("authorization", "Bearer ".into())]),
        ("unknown token", vec![("authorization", unknown)]),
        ("revoked token", vec![("authorization", revoked)]),
        ("over-long bearer", vec![("authorization", long)]),
        (
            "bad bearer beside a live cookie",
            vec![
                ("authorization", "Bearer nope".into()),
                ("cookie", cookie(&s)),
            ],
        ),
    ];
    let paths = [
        (Method::GET, "/api/v1/cameras"),
        (Method::GET, "/api/v1/nope"),
        (Method::PUT, PREFS),
        (Method::GET, "/api/v1/session"),
        (Method::PATCH, "/api/v1/storage"),
        (Method::GET, "/api/v1/recordings/x/file"),
    ];
    let mut first: Option<(String, Shape)> = None;
    let mut diffs = Vec::new();
    for (label, hs) in &creds {
        for (m, p) in &paths {
            let mut r = req(m.clone(), *p);
            for (k, v) in hs {
                r = r.h(k, v.clone());
            }
            let sh = shape(send(&a, r).await).await;
            let probe = format!("{label}: {m} {p}");
            match &first {
                None => first = Some((probe, sh)),
                Some((p0, s0)) => {
                    if &sh != s0 {
                        diffs.push(format!("{probe}: {sh:?}\n   vs {p0}: {s0:?}"));
                    }
                }
            }
        }
    }
    assert_eq!(first.unwrap().1.0, StatusCode::UNAUTHORIZED);
    assert!(diffs.is_empty(), "401 shapes differ:\n{}", diffs.join("\n"));
    assert!(alive(&a, &s).await, "the live cookie was cleared");
}

/// A token revoked between two requests is refused on the next one, on every protected row and
/// for `HEAD`; another token is unaffected.
#[tokio::test]
async fn a_revoked_token_is_refused_on_the_next_request_on_every_row() {
    let a = app();
    let (admin, admin_id) = a.add_token(Role::Admin);
    let paths = [
        "/api/v1/openapi.json",
        "/api/v1/cameras",
        "/api/v1/recordings",
        "/api/v1/storage",
    ];
    for p in paths {
        let resp = send(&a, req(Method::GET, p).h("authorization", admin.clone())).await;
        // The recordings list needs its query (a `400` past the layer); any non-`401` passed it.
        assert_ne!(resp.status(), StatusCode::UNAUTHORIZED, "{p} before");
    }
    a.revoke(&admin_id);
    for p in paths {
        for m in [Method::GET, Method::HEAD] {
            let resp = send(&a, req(m.clone(), p).h("authorization", admin.clone())).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{m} {p} after");
        }
        let resp = send(
            &a,
            req(Method::GET, p).h("authorization", a.viewer_bearer.clone()),
        )
        .await;
        assert_ne!(resp.status(), StatusCode::UNAUTHORIZED, "{p} other token");
    }
}

/// A token of any role is refused (`403`) on every session-only row and method, and its
/// `DELETE /api/v1/session` ends no session; an unlisted method there is `405`.
#[tokio::test]
async fn an_admin_token_never_acts_on_a_session_only_row() {
    let a = app();
    let s = log_in(&a).await;
    let (admin, _) = a.add_token(Role::Admin);
    for (m, p) in [
        (Method::GET, "/api/v1/session"),
        (Method::HEAD, "/api/v1/session"),
        (Method::DELETE, "/api/v1/session"),
        (Method::GET, PREFS),
        (Method::HEAD, PREFS),
        (Method::PUT, PREFS),
    ] {
        let mut r = req(m.clone(), p)
            .h("authorization", admin.clone())
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone());
        if m == Method::PUT {
            r = r.raw(br#"{"grid_max":5}"#);
        }
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{m} {p}");
        assert!(resp.headers().get("allow").is_none(), "{m} {p}");
        assert!(set_cookies(resp.headers()).is_empty(), "{m} {p}");
    }
    assert!(alive(&a, &s).await);
    assert_ne!(a.grid_max(1), 5);
    let resp = send(
        &a,
        req(Method::PATCH, PREFS).h("authorization", admin.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.headers()["allow"], "GET, HEAD, PUT");
}

/// `Authorization` is looked at up to 128 bytes (ADR 0009 section 6.1 step 1): padding spaces
/// after the scheme up to 128 bytes keep a valid token valid, one more byte is a `401`. The
/// scheme is case-insensitive; a tab or a missing space is no separator.
#[tokio::test]
async fn the_authorization_length_boundary_is_exact() {
    let a = app();
    let token = a.viewer_bearer.trim_start_matches("Bearer ").to_owned();
    let pad = |n: usize| format!("Bearer {}{token}", " ".repeat(n));
    let base = pad(0).len();
    assert!(base < 128);
    let at = pad(128 - base);
    assert_eq!(at.len(), 128);
    let over = pad(129 - base);
    for (value, want) in [
        (at, StatusCode::OK),
        (over, StatusCode::UNAUTHORIZED),
        (format!("bEaReR {token}"), StatusCode::OK),
        (format!("Bearer\t{token}"), StatusCode::UNAUTHORIZED),
        (format!("Bearer{token}"), StatusCode::UNAUTHORIZED),
        // A trailing space makes the token fail to parse (by design, `auth::bearer_token`).
        (format!("Bearer {token} "), StatusCode::UNAUTHORIZED),
        (format!("Bearer {token} x"), StatusCode::UNAUTHORIZED),
        (format!("Token {token}"), StatusCode::UNAUTHORIZED),
    ] {
        let resp = send(
            &a,
            req(Method::GET, "/api/v1/storage").h("authorization", value.clone()),
        )
        .await;
        assert_eq!(resp.status(), want, "{value:?}");
    }
}

// ---- CSRF ---------------------------------------------------------------------------------------

/// A CSRF token is bound to its session: Bob's cookie with Alice's token is refused on every row
/// that requires the header, and neither session nor Bob's preferences change.
#[tokio::test]
async fn a_csrf_token_never_crosses_sessions() {
    let a = app();
    let alice = log_in_as(&a, "alice").await;
    let bob = log_in_as(&a, "bob").await;
    let crossed = Session {
        id: bob.id.clone(),
        csrf: alice.csrf.clone(),
    };
    let resp = send(&a, put_prefs(&crossed, 7)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(resp).await, "csrf_failed");
    for (m, p) in [
        (Method::DELETE, "/api/v1/session"),
        (Method::GET, "/api/v1/recordings/x/file"),
        (Method::HEAD, "/api/v1/recordings/x/file"),
    ] {
        let resp = send(
            &a,
            req(m.clone(), p)
                .h("cookie", cookie(&bob))
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", alice.csrf.clone()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{m} {p}");
    }
    assert!(alive(&a, &bob).await);
    assert!(alive(&a, &alice).await);
    assert_ne!(a.grid_max(2), 7);
    // Control: Bob's own token works.
    let resp = send(&a, put_prefs(&bob, 7)).await;
    assert!(resp.status().is_success(), "{}", resp.status());
    assert_eq!(a.grid_max(2), 7);
}

/// The CSRF token counts only in `X-Wardenlens-Csrf`: in another header, the query string or a
/// cookie it is no proof.
#[tokio::test]
async fn the_csrf_token_counts_only_in_its_own_header() {
    let a = app();
    let s = log_in(&a).await;
    let body = br#"{"grid_max":9}"#;
    let tries = vec![
        req(Method::PUT, PREFS).h("x-csrf-token", s.csrf.clone()),
        req(Method::PUT, PREFS).h("x-wardenlens-csrf-token", s.csrf.clone()),
        req(Method::PUT, PREFS).h("csrf", s.csrf.clone()),
        req(Method::PUT, format!("{PREFS}?x-wardenlens-csrf={}", s.csrf)),
        req(Method::PUT, PREFS).h("cookie", format!("x-wardenlens-csrf={}", s.csrf)),
        req(Method::PUT, PREFS).h("x-wardenlens-csrf", format!(" {}", s.csrf)),
        req(Method::PUT, PREFS).h("x-wardenlens-csrf", s.csrf.to_uppercase()),
        req(Method::PUT, PREFS).h("x-wardenlens-csrf", format!("{},{}", s.csrf, s.csrf)),
    ];
    for r in tries {
        let label = format!("{} {:?}", r.uri, r.headers);
        let resp = send(
            &a,
            r.h("cookie", cookie(&s)).h("origin", ORIGIN_OK).raw(body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{label}");
    }
    assert_ne!(a.grid_max(1), 9);
}

/// `Sec-Fetch-Site` on a cookie `GET`: only `same-origin` and `none`, exactly, once.
#[tokio::test]
async fn sec_fetch_site_is_an_exact_single_value() {
    let a = app();
    let s = log_in(&a).await;
    let send_with = |vals: Vec<&'static str>| {
        let mut r = req(Method::GET, "/api/v1/cameras").h("cookie", cookie(&s));
        for v in vals {
            r = r.h("sec-fetch-site", v);
        }
        send(&a, r)
    };
    for (vals, want) in [
        (vec!["same-origin"], StatusCode::OK),
        (vec!["none"], StatusCode::OK),
        (vec!["same-site"], StatusCode::FORBIDDEN),
        (vec!["cross-site"], StatusCode::FORBIDDEN),
        (vec!["Same-Origin"], StatusCode::FORBIDDEN),
        (vec![""], StatusCode::FORBIDDEN),
        (vec!["same-origin, cross-site"], StatusCode::FORBIDDEN),
        (vec!["same-origin", "same-origin"], StatusCode::FORBIDDEN),
        (vec!["same-origin", "cross-site"], StatusCode::FORBIDDEN),
    ] {
        let label = format!("{vals:?}");
        assert_eq!(send_with(vals).await.status(), want, "{label}");
    }
}

// ---- 405 on a listed path is never forwarded -------------------------------------------------

/// With every proof a handler could want (cookie, `Origin`, CSRF header, a valid body), an
/// unlisted method on a listed path is `405` with the table's `Allow` and changes nothing: the
/// preferences stay, the session stays, and no `last_seen` is written.
#[tokio::test]
async fn an_unlisted_method_with_every_proof_is_405_and_changes_nothing() {
    let a = app_with(SessionLimits::new(600, 86_400).unwrap());
    let s = log_in(&a).await;
    a.advance_ms(120_000);
    let flushes = a.fake.with(|d| d.flushes);
    for (m, p, allow) in [
        (Method::PATCH, PREFS, "GET, HEAD, PUT"),
        (Method::POST, PREFS, "GET, HEAD, PUT"),
        (Method::DELETE, PREFS, "GET, HEAD, PUT"),
        (Method::PATCH, "/api/v1/session", "POST, GET, HEAD, DELETE"),
        (Method::PUT, "/api/v1/session", "POST, GET, HEAD, DELETE"),
        (
            Method::OPTIONS,
            "/api/v1/session",
            "POST, GET, HEAD, DELETE",
        ),
        (Method::TRACE, "/api/v1/cameras", "GET, HEAD"),
        (Method::from_bytes(b"put").unwrap(), PREFS, "GET, HEAD, PUT"),
        (
            Method::from_bytes(b"delete").unwrap(),
            "/api/v1/session",
            "POST, GET, HEAD, DELETE",
        ),
    ] {
        let resp = send(
            &a,
            req(m.clone(), p)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK)
                .h("sec-fetch-site", "same-origin")
                .h("x-wardenlens-csrf", s.csrf.clone())
                .raw(br#"{"grid_max":11}"#),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{m} {p}");
        let allows: Vec<_> = resp.headers().get_all("allow").iter().collect();
        assert_eq!(allows.len(), 1, "{m} {p}");
        assert_eq!(allows[0], allow, "{m} {p}");
        assert!(set_cookies(resp.headers()).is_empty(), "{m} {p}");
        assert_eq!(error_code(resp).await, "method_not_allowed", "{m} {p}");
    }
    assert_ne!(a.grid_max(1), 11);
    assert_eq!(a.fake.with(|d| d.sessions.len()), 1);
    assert_eq!(a.fake.with(|d| d.flushes), flushes, "a 405 wrote last_seen");
}

// ---- revoked-session reuse ------------------------------------------------------------------------

/// A session replaced by a new login that presented it, or ended by a logout, is dead on every
/// row for every method, and presenting it again never revives it.
#[tokio::test]
async fn a_replaced_or_logged_out_session_stays_dead() {
    let a = app();
    let old = log_in(&a).await;
    // A login that presents the old cookie revokes it (ADR 0009 section 3.5).
    let resp = send(&a, login("alice").h("cookie", cookie(&old))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let fresh_id = set_cookies(resp.headers())
        .into_iter()
        .find(|c| !c.starts_with(&format!("{COOKIE}=;")))
        .unwrap();
    assert!(!fresh_id.contains(&old.id));
    for _ in 0..3 {
        for (m, p) in [
            (Method::GET, "/api/v1/session"),
            (Method::HEAD, "/api/v1/session"),
            (Method::GET, "/api/v1/cameras"),
            (Method::DELETE, "/api/v1/session"),
        ] {
            let resp = send(
                &a,
                req(m.clone(), p)
                    .h("cookie", cookie(&old))
                    .h("origin", ORIGIN_OK)
                    .h("x-wardenlens-csrf", old.csrf.clone()),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{m} {p}");
        }
        let resp = send(&a, put_prefs(&old, 4)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    assert_ne!(a.grid_max(1), 4);
}

// ---- token store outages ----------------------------------------------------------------------------

struct Outage(TokenStoreError);

impl TokenStore for Outage {
    fn find(
        &self,
        _id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let e = match self.0 {
            TokenStoreError::Unavailable => TokenStoreError::Unavailable,
            _ => TokenStoreError::Failed,
        };
        std::future::ready(Err(e))
    }
}

/// A token store that fails is never a pass: `503` with `Retry-After` when unavailable, `500`
/// otherwise; a request without a well-formed token is still the plain `401` (the store is not
/// asked), and the public health answers regardless.
#[tokio::test]
async fn a_token_store_outage_never_lets_a_request_through() {
    let tok = format!("Bearer {}", Token::generate().unwrap().expose());
    for (e, want) in [
        (
            TokenStoreError::Unavailable,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (TokenStoreError::Failed, StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let app = wardenlens_api::router(
            Arc::new(Outage(e)),
            NoDir,
            NoStatus,
            NoStorage,
            common::NoLister,
            wardenlens_core::storage::MemorySegmentFiles::new(),
        );
        for p in ["/api/v1/storage", "/api/v1/nope", "/api/v1/cameras/x"] {
            let resp = send_to(&app, req(Method::GET, p).h("authorization", tok.clone())).await;
            assert_eq!(resp.status(), want, "{p}");
            if want == StatusCode::SERVICE_UNAVAILABLE {
                assert_eq!(resp.headers()["retry-after"], "5", "{p}");
            }
            let resp = send_to(&app, req(Method::GET, p).h("authorization", "Bearer x")).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{p} malformed");
        }
        let resp = send_to(
            &app,
            req(Method::GET, "/api/v1/health").h("authorization", tok.clone()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

// ---- the 503 stand-in router ------------------------------------------------------------------------

/// A token store holding one viewer token, and its `Bearer ...` value.
fn viewer_tokens() -> (Arc<Tokens>, String) {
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
    (Arc::new(tokens), format!("Bearer {}", token.expose()))
}

/// The stand-in router: outside the two exempt paths a cookie is no credential, a token is
/// checked and the table rules hold (405 with `Allow`, 404 after authentication); on the exempt
/// paths every method and credential gets the same `503` with no `Allow`.
#[tokio::test]
async fn the_stand_in_router_keeps_the_table_outside_the_exemption() {
    let (tokens, bearer) = viewer_tokens();
    let app = wardenlens_api::router_with_sessions_unavailable(
        tokens,
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
        None,
    );
    let ok = send_to(
        &app,
        req(Method::GET, "/api/v1/storage").h("authorization", bearer.clone()),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);
    let resp = send_to(
        &app,
        req(Method::GET, "/api/v1/storage").h("cookie", format!("{COOKIE}={}", "a".repeat(43))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = send_to(
        &app,
        req(Method::DELETE, "/api/v1/storage").h("authorization", bearer.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.headers()["allow"], "GET, HEAD");
    let resp = send_to(
        &app,
        req(Method::GET, "/api/v1/session/x").h("authorization", bearer.clone()),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "a sub-path of an exempt path"
    );
    let mut first: Option<Shape> = None;
    for p in ["/api/v1/session", PREFS] {
        for m in [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::from_bytes(b"PROPFIND").unwrap(),
        ] {
            for cred in [None, Some(bearer.clone()), Some("Bearer junk".to_owned())] {
                let mut r = req(m.clone(), p);
                if let Some(c) = &cred {
                    r = r.h("authorization", c.clone());
                }
                let mut sh = shape(send_to(&app, r).await).await;
                assert_eq!(sh.0, StatusCode::SERVICE_UNAVAILABLE, "{m} {p} {cred:?}");
                if m == Method::HEAD {
                    sh.2.clear();
                }
                sh.1.retain(|(k, _)| k != "content-length");
                sh.2.clear();
                match &first {
                    None => first = Some(sh),
                    Some(s0) => assert_eq!(&sh, s0, "{m} {p} {cred:?}"),
                }
            }
        }
    }
}

// ---- Origin: one predicate for every credential ------------------------------------------------

/// The `Origin` verdict is one predicate: for every spelling, a bearer `GET`, a cookie `GET` and
/// a cookie `PUT` (with its CSRF header) agree on allowed or `origin_not_allowed`, and the
/// equivalent spellings of the configured origin are allowed.
#[tokio::test]
async fn one_origin_verdict_for_bearer_and_cookie_over_every_spelling() {
    let a = app();
    let s = log_in(&a).await;
    let cases: Vec<(Vec<u8>, bool)> = vec![
        (b"https://nvr.example".to_vec(), true),
        (b"HTTPS://NVR.EXAMPLE".to_vec(), true),
        (b"https://nvr.example:443".to_vec(), true),
        (b"https://Nvr.Example:443".to_vec(), true),
        (b"http://nvr.example".to_vec(), false),
        (b"https://nvr.example:8443".to_vec(), false),
        (b"https://nvr.example.".to_vec(), false),
        (b"https://nvr.example/".to_vec(), false),
        (b"https://nvr.example?x".to_vec(), false),
        (b"https://user@nvr.example".to_vec(), false),
        (b"https://nvr.example#".to_vec(), false),
        (b"https://xn--nvr-example".to_vec(), false),
        (b"https://nvr.example.evil".to_vec(), false),
        (b"https://evil.nvr.example".to_vec(), false),
        (b"https://nvr\xc3\xa9.example".to_vec(), false),
        (b"https://nvr.example:".to_vec(), false),
        (b"https://nvr.example:65979".to_vec(), false),
        (b"null".to_vec(), false),
        (b"".to_vec(), false),
        (b" https://nvr.example".to_vec(), false),
    ];
    let build = |m: Method, o: &[u8]| {
        let mut r = Request::builder()
            .method(m.clone())
            .uri(if m == Method::PUT {
                PREFS
            } else {
                "/api/v1/cameras"
            });
        r = r.header("origin", axum::http::HeaderValue::from_bytes(o).unwrap());
        r
    };
    for (o, allowed) in cases {
        let label = String::from_utf8_lossy(&o).into_owned();
        let mut verdicts = Vec::new();
        for kind in ["bearer", "cookie get", "cookie put"] {
            let rb = match kind {
                "bearer" => build(Method::GET, &o).header("authorization", a.viewer_bearer.clone()),
                "cookie get" => build(Method::GET, &o).header("cookie", cookie(&s)),
                _ => build(Method::PUT, &o)
                    .header("cookie", cookie(&s))
                    .header("x-wardenlens-csrf", s.csrf.clone())
                    .header("content-type", "application/json")
                    .header("content-length", "14"),
            };
            let body = if kind == "cookie put" {
                Body::from(&br#"{"grid_max":2}"#[..])
            } else {
                Body::empty()
            };
            let mut r = rb.body(body).unwrap();
            r.extensions_mut()
                .insert(ConnectInfo(LAN.parse::<SocketAddr>().unwrap()));
            let resp = a.app.clone().oneshot(r).await.unwrap();
            let st = resp.status();
            let refused =
                st == StatusCode::FORBIDDEN && error_code(resp).await == "origin_not_allowed";
            assert!(
                refused || st.is_success(),
                "{kind} {label:?}: unexpected {st}"
            );
            verdicts.push(!refused);
        }
        assert_eq!(
            verdicts,
            vec![allowed; 3],
            "{label:?}: [bearer, cookie get, cookie put] allowed"
        );
    }
}
