//! Round-2 adversarial tests of the one authentication layer (#293, ADR 0009 sections 3, 4 and 6)
//! through the public routers: the routers without live sessions (no-session and the 503 stand-in
//! mode), bearer `Origin` on every row, the idle boundary, refusals never keeping a session
//! alive, `HEAD` against `GET` for every row, and `Allow` naming exactly the listed methods.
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

async fn error_code(resp: Response<Body>) -> String {
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    v["error"].as_str().unwrap_or_default().to_owned()
}

const PREFS: &str = "/api/v1/me/preferences";

// ---- shared helpers of round 2 ------------------------------------------------------------------

/// Every concrete path of the route table, with `{id}` filled in.
const ROW_PATHS: [&str; 9] = [
    "/api/v1/health",
    "/api/v1/session",
    PREFS,
    "/api/v1/openapi.json",
    "/api/v1/cameras",
    "/api/v1/cameras/x",
    "/api/v1/recordings",
    "/api/v1/recordings/x/file",
    "/api/v1/storage",
];

/// The `GET` rows that need a credential, concrete.
const PROTECTED_GETS: [&str; 6] = [
    "/api/v1/openapi.json",
    "/api/v1/cameras",
    "/api/v1/cameras/x",
    "/api/v1/recordings",
    "/api/v1/recordings/x/file",
    "/api/v1/storage",
];

fn token_store_with_viewer() -> (Arc<Tokens>, String) {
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

fn plain_router() -> (Router, String) {
    let (tokens, bearer) = token_store_with_viewer();
    let app = wardenlens_api::router(
        tokens,
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
    );
    (app, bearer)
}

fn unavailable_router() -> (Router, String) {
    let (tokens, bearer) = token_store_with_viewer();
    let app = wardenlens_api::router_with_sessions_unavailable(
        tokens,
        NoDir,
        NoStatus,
        NoStorage,
        common::NoLister,
        wardenlens_core::storage::MemorySegmentFiles::new(),
        None,
    );
    (app, bearer)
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

fn probes() -> Vec<(Method, String)> {
    let mut out = Vec::new();
    let methods = [
        Method::GET,
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::TRACE,
        Method::from_bytes(b"PROPFIND").unwrap(),
        Method::from_bytes(b"get").unwrap(),
    ];
    let mut paths: Vec<String> = ROW_PATHS
        .iter()
        .filter(|p| **p != "/api/v1/health")
        .map(|p| (*p).to_owned())
        .collect();
    paths.extend(
        [
            "/api/v1/nope",
            "/api/v1/cameras/x/y",
            "/api/v1/cameras/",
            "/api/",
            "/api/v1/session/",
        ]
        .map(str::to_owned),
    );
    for m in &methods {
        for p in &paths {
            out.push((m.clone(), p.clone()));
        }
    }
    out
}

/// Every unauthenticated answer of `app` outside `skip` has one shape (the `HEAD` body aside).
async fn assert_one_unauthenticated_shape(app: &Router, skip: &[&str], label: &str) {
    let mut first: Option<(String, Shape)> = None;
    let mut diffs = Vec::new();
    for (m, p) in probes() {
        // The login is public (its own refusals are its business).
        if skip.contains(&p.as_str()) || (m == Method::POST && p == "/api/v1/session") {
            continue;
        }
        let mut sh = shape(send_to(app, req(m.clone(), p.as_str())).await).await;
        if m == Method::HEAD {
            "{\"error\":\"unauthorized\"}".clone_into(&mut sh.2);
        }
        let probe = format!("{m} {p}");
        match &first {
            None => first = Some((probe, sh)),
            Some((p0, s0)) => {
                if &sh != s0 {
                    diffs.push(format!("{probe}: {sh:?}\n   vs {p0}: {s0:?}"));
                }
            }
        }
    }
    let (_, s0) = first.unwrap();
    assert_eq!(s0.0, StatusCode::UNAUTHORIZED, "{label}");
    assert!(
        diffs.is_empty(),
        "{label}: unauthenticated answers differ:\n{}",
        diffs.join("\n")
    );
}

// ---- routers without live sessions --------------------------------------------------------------

/// The router without sessions: no unauthenticated answer tells a session path, a listed path,
/// an unlisted method or an unknown path apart, and none names methods in `Allow`.
#[tokio::test]
async fn a_router_without_sessions_gives_one_unauthenticated_shape() {
    let (app, _) = plain_router();
    assert_one_unauthenticated_shape(&app, &[], "no sessions").await;
}

/// The `503` stand-in mode: outside the two exempt paths the same holds.
#[tokio::test]
async fn the_unavailable_router_gives_one_unauthenticated_shape_outside_the_exemption() {
    let (app, _) = unavailable_router();
    assert_one_unauthenticated_shape(&app, &["/api/v1/session", PREFS], "unavailable").await;
}

/// The live-session router, with the full probe matrix (extension and lower-case methods,
/// `TRACE`, trailing slashes) rather than round 1's sample.
#[tokio::test]
async fn the_session_router_gives_one_unauthenticated_shape_over_the_full_matrix() {
    let a = app();
    assert_one_unauthenticated_shape(&a.app, &[], "sessions").await;
}

/// With a token on the router without sessions: the session paths are unknown (`404`), a listed
/// path with an unlisted method is `405` naming exactly the router's methods.
#[tokio::test]
async fn a_token_on_the_router_without_sessions_sees_no_session_routes() {
    let (app, bearer) = plain_router();
    for (m, p) in [
        (Method::GET, "/api/v1/session"),
        (Method::POST, "/api/v1/session"),
        (Method::DELETE, "/api/v1/session"),
        (Method::GET, PREFS),
        (Method::PUT, PREFS),
    ] {
        let resp = send_to(&app, req(m.clone(), p).h("authorization", bearer.clone())).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{m} {p}");
        assert!(resp.headers().get("allow").is_none(), "{m} {p}");
    }
    let resp = send_to(
        &app,
        req(Method::PATCH, "/api/v1/cameras").h("authorization", bearer.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.headers()["allow"], "GET, HEAD");
}

// ---- Allow names exactly the methods of the path ------------------------------------------------

/// After authentication an unlisted method is `405` with one `Allow` naming the listed methods,
/// in the live-session router; and every method that `Allow` names is really not refused as
/// `405` (no method is advertised that the layer then rejects, none served is left out).
#[tokio::test]
async fn allow_names_exactly_the_methods_the_layer_lets_through() {
    let a = app();
    let s = log_in(&a).await;
    let expected = [
        ("/api/v1/session", "POST, GET, HEAD, DELETE"),
        (PREFS, "GET, HEAD, PUT"),
        ("/api/v1/openapi.json", "GET, HEAD"),
        ("/api/v1/cameras", "GET, HEAD"),
        ("/api/v1/cameras/x", "GET, HEAD"),
        ("/api/v1/recordings", "GET, HEAD"),
        ("/api/v1/recordings/x/file", "GET, HEAD"),
        ("/api/v1/storage", "GET, HEAD"),
        ("/api/v1/health", "GET, HEAD"),
    ];
    for (path, allow) in expected {
        let resp = send(
            &a,
            req(Method::PATCH, path)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", s.csrf.clone()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
        let allows: Vec<_> = resp.headers().get_all("allow").iter().collect();
        assert_eq!(allows.len(), 1, "{path}");
        assert_eq!(allows[0], allow, "{path}");
        for m in allow.split(", ") {
            let resp = send(
                &a,
                req(Method::from_bytes(m.as_bytes()).unwrap(), path)
                    .h("authorization", a.viewer_bearer.clone()),
            )
            .await;
            assert_ne!(
                resp.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{m} {path} is advertised in Allow"
            );
        }
    }
}

// ---- bearer callers and Origin --------------------------------------------------------------------

/// A bearer caller's `Origin`, when present, must be allowed on every non-public row (section
/// 4.2: any method, any credential); `Sec-Fetch-Site` is a cookie rule and does not apply.
#[tokio::test]
async fn a_bearer_origin_is_checked_on_every_protected_get_row() {
    let a = app();
    for path in PROTECTED_GETS {
        for o in ["https://evil.example", "null", "", "https://nvr.example/"] {
            let resp = send(
                &a,
                req(Method::GET, path)
                    .h("authorization", a.viewer_bearer.clone())
                    .h("origin", o),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path} Origin {o:?}");
            assert_eq!(error_code(resp).await, "origin_not_allowed", "{path} {o:?}");
        }
        let resp = send(
            &a,
            req(Method::GET, path)
                .h("authorization", a.viewer_bearer.clone())
                .h("origin", ORIGIN_OK)
                .h("origin", ORIGIN_OK),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path} two Origins");
        // HEAD has its GET row's verdict for a bearer too.
        let resp = send(
            &a,
            req(Method::HEAD, path)
                .h("authorization", a.viewer_bearer.clone())
                .h("origin", "https://evil.example"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "HEAD {path}");
        let resp = send(
            &a,
            req(Method::GET, path)
                .h("authorization", a.viewer_bearer.clone())
                .h("origin", ORIGIN_OK)
                .h("sec-fetch-site", "cross-site"),
        )
        .await;
        assert_ne!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{path} allowed Origin"
        );
        assert_ne!(resp.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

/// A session id is not a token and a token is not a session id, whichever header carries it.
#[tokio::test]
async fn a_session_id_and_a_token_are_never_each_other() {
    let a = app();
    let s = log_in(&a).await;
    let token = a.viewer_bearer.trim_start_matches("Bearer ").to_owned();
    for r in [
        req(Method::GET, "/api/v1/cameras").h("authorization", format!("Bearer {}", s.id)),
        req(Method::GET, "/api/v1/session").h("authorization", format!("Bearer {}", s.id)),
        req(Method::GET, "/api/v1/cameras").h("cookie", format!("{COOKIE}={token}")),
        req(Method::GET, "/api/v1/cameras").h("authorization", format!("Bearer {}", s.csrf)),
    ] {
        let label = format!("{:?}", r.headers);
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{label}");
        assert!(set_cookies(resp.headers()).is_empty(), "{label}");
    }
    // The CSRF token has the shape of a session id: an unknown id, so `401` (as any
    // well-formed id with no live session does), never the session it belongs to.
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/cameras").h("cookie", format!("{COOKIE}={}", s.csrf)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

// ---- expiry and refusals over time ----------------------------------------------------------------

/// The idle limit ends a session at the exact millisecond (`now >= limit`), and the bootstrap's
/// `idle_expires_at_ms` names it.
#[tokio::test]
async fn the_idle_limit_ends_a_session_at_the_exact_millisecond() {
    let a = app_with(SessionLimits::new(600, 86_400).unwrap());
    let early = log_in(&a).await;
    let late = log_in(&a).await;
    let limit = T0 + 600_000;
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/session").h("cookie", cookie(&early)),
    )
    .await;
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    assert_eq!(v["idle_expires_at_ms"].as_i64().unwrap(), limit);
    a.set_ms(limit - 1);
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/storage").h("cookie", cookie(&early)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "one millisecond before");
    a.set_ms(limit);
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/storage").h("cookie", cookie(&late)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "at the limit");
    assert!(!clears(resp.headers()));
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/storage").h("cookie", cookie(&early)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "the used session lives on");
}

/// No refused cookie request keeps a session alive: an unknown path, an unlisted method, a
/// bearer-only refusal, a foreign `Origin`, a cross-site `Sec-Fetch-Site`, a missing CSRF header
/// on the media `GET`, and a logout refused for its CSRF header. Sent one millisecond before the
/// idle limit, every one leaves the session to end at the limit.
#[tokio::test]
async fn no_refused_cookie_request_keeps_a_session_alive() {
    let a = app_with(SessionLimits::new(600, 86_400).unwrap());
    let s = log_in(&a).await;
    let limit = T0 + 600_000;
    a.set_ms(limit - 1);
    let refused = vec![
        req(Method::GET, "/api/v1/nope"),
        req(Method::PATCH, "/api/v1/cameras"),
        req(Method::from_bytes(b"PROPFIND").unwrap(), PREFS),
        req(Method::GET, "/api/v1/cameras").h("origin", "https://evil.example"),
        req(Method::GET, PREFS).h("sec-fetch-site", "cross-site"),
        req(Method::GET, "/api/v1/recordings/x/file"),
        req(Method::HEAD, "/api/v1/recordings/x/file"),
        req(Method::DELETE, "/api/v1/session").h("origin", ORIGIN_OK),
        req(Method::PUT, PREFS)
            .h("origin", ORIGIN_OK)
            .raw(br#"{"grid_max":3}"#),
    ];
    for r in refused {
        let label = format!("{} {}", r.method, r.uri);
        let resp = send(&a, r.h("cookie", cookie(&s))).await;
        assert!(
            resp.status().is_client_error(),
            "{label} answered {}",
            resp.status()
        );
    }
    a.set_ms(limit);
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/storage").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "a refused request kept the session alive"
    );
}

/// A refused logout keeps the session; a logout that passes does not write `last_seen`; and a
/// cookie `HEAD` of the bootstrap is a request like the `GET` (it keeps the session alive).
#[tokio::test]
async fn a_logout_writes_no_last_seen_and_a_head_bootstrap_does() {
    let a = app_with(SessionLimits::new(600, 86_400).unwrap());
    let s = log_in(&a).await;
    let flushes = || a.fake.with(|d| d.flushes);
    a.advance_ms(120_000);
    let before = flushes();
    let resp = send(
        &a,
        req(Method::HEAD, "/api/v1/session").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(flushes(), before + 1, "HEAD bootstrap wrote last_seen");
    a.advance_ms(120_000);
    let resp = send(
        &a,
        req(Method::DELETE, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(flushes(), before + 1, "the logout wrote last_seen");
    assert_eq!(a.fake.with(|d| d.sessions.len()), 0);
}

// ---- HEAD against GET ---------------------------------------------------------------------------

/// For every protected `GET` row, a bearer `HEAD` and `GET` have the same status, and a cookie
/// `HEAD` needs exactly what the cookie `GET` needs (the CSRF header on the media row).
#[tokio::test]
async fn a_head_has_the_status_of_its_get_for_bearer_and_cookie() {
    let a = app();
    let s = log_in(&a).await;
    for path in PROTECTED_GETS.iter().chain(&["/api/v1/session", PREFS]) {
        for creds in [
            vec![("authorization", a.viewer_bearer.clone())],
            vec![("cookie", cookie(&s))],
            vec![
                ("cookie", cookie(&s)),
                ("x-wardenlens-csrf", s.csrf.clone()),
            ],
        ] {
            let mut get = req(Method::GET, *path);
            let mut head = req(Method::HEAD, *path);
            for (k, v) in &creds {
                get = get.h(k, v.clone());
                head = head.h(k, v.clone());
            }
            let g = send(&a, get).await.status();
            let h = send(&a, head).await.status();
            assert_eq!(
                g,
                h,
                "{path} {:?}",
                creds.iter().map(|c| c.0).collect::<Vec<_>>()
            );
        }
    }
}
