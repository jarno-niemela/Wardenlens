//! The event WebSocket's route through the one authentication layer (#300, ADR 0007 section 9,
//! ADR 0009 rule R1): no credential is `401`, a foreign or missing `Origin` is `403`, a token in
//! the URL is not a credential, and a request that passes the layer reaches the upgrade handler.
//! These requests are `oneshot` (no upgradable connection), so a request that passes the layer
//! ends at the library's own upgrade refusal; the upgrade itself is tested over real accept
//! loops in `wardenlens-cli`.
#![expect(clippy::unwrap_used, clippy::indexing_slicing, reason = "test code")]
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
    App { app, viewer_bearer }
}

fn app() -> App {
    app_with(SessionLimits::DEFAULT)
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

#[derive(Clone)]
struct Session {
    id: String,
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
    Session { id }
}

async fn log_in(a: &App) -> Session {
    log_in_as(a, "alice").await
}

fn cookie(s: &Session) -> String {
    format!("{COOKIE}={}", s.id)
}

const WS: &str = "/api/v1/events/ws";

/// A well-formed upgrade request.
fn upgrade(uri: &str) -> Req {
    req(Method::GET, uri)
        .h("connection", "Upgrade")
        .h("upgrade", "websocket")
        .h("sec-websocket-version", "13")
        .h("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
}

/// What the library answers a well-formed upgrade it cannot perform (`oneshot` has no upgradable
/// connection): the request got past the layer into the handler's extractors.
fn reached_the_handler(status: StatusCode) -> bool {
    status == StatusCode::UPGRADE_REQUIRED
}

#[tokio::test]
async fn an_upgrade_without_a_credential_is_401_and_never_reaches_the_handler() {
    let a = app();
    for (name, r) in [
        ("none", upgrade(WS)),
        (
            "bad bearer",
            upgrade(WS).h("authorization", "Bearer wl_nope"),
        ),
        (
            "basic",
            upgrade(WS).h("authorization", "Basic dXNlcjpwYXNz"),
        ),
        ("allowed origin only", upgrade(WS).h("origin", ORIGIN_OK)),
        (
            "foreign origin only",
            upgrade(WS).h("origin", "https://evil.example"),
        ),
        (
            "cookie that is no session",
            upgrade(WS).h("cookie", format!("{COOKIE}=garbage")),
        ),
    ] {
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{name}");
    }
}

/// Credentials are never read from the URL: a valid token in the query or the path is not one.
#[tokio::test]
async fn a_credential_in_the_url_is_not_a_credential() {
    let a = app();
    let token = a.viewer_bearer.trim_start_matches("Bearer ").to_owned();
    let cs = log_in(&a).await;
    for uri in [
        format!("{WS}?token={token}"),
        format!("{WS}?access_token={token}"),
        format!("{WS}?authorization=Bearer%20{token}"),
        format!("{WS}?session={}", cs.id),
        format!("{WS}?{COOKIE}={}", cs.id),
    ] {
        let resp = send(&a, upgrade(&uri)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
    }
    // `Sec-WebSocket-Protocol` carries no credential either.
    let resp = send(&a, upgrade(WS).h("sec-websocket-protocol", token)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// A bearer client is not a browser with ambient credentials: it may omit `Origin`, and when it
/// sends one it must be allowed.
#[tokio::test]
async fn a_bearer_upgrade_with_a_foreign_origin_is_403_and_without_one_reaches_the_handler() {
    let a = app();
    let bearer = a.viewer_bearer.clone();
    let ok = send(&a, upgrade(WS).h("authorization", bearer.clone())).await;
    assert!(reached_the_handler(ok.status()), "{}", ok.status());
    let ok = send(
        &a,
        upgrade(WS)
            .h("authorization", bearer.clone())
            .h("origin", ORIGIN_OK),
    )
    .await;
    assert!(reached_the_handler(ok.status()), "{}", ok.status());
    for origin in [
        "https://evil.example",
        "http://nvr.example",
        "https://nvr.example:8443",
        "https://nvr.example.evil.example",
        "null",
        "",
    ] {
        let resp = send(
            &a,
            upgrade(WS)
                .h("authorization", bearer.clone())
                .h("origin", origin),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{origin:?}");
        assert_eq!(error_code(resp).await, "origin_not_allowed", "{origin:?}");
    }
    // Two `Origin` headers, one of them allowed, is still refused.
    let resp = send(
        &a,
        upgrade(WS)
            .h("authorization", bearer)
            .h("origin", ORIGIN_OK)
            .h("origin", "https://evil.example"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// A cookie upgrade **requires** an allowed `Origin`: a browser cannot set a header on a
/// `WebSocket`, so the cookie alone proves nothing (ADR 0009 rule R1).
#[tokio::test]
async fn a_cookie_upgrade_requires_an_allowed_origin() {
    let a = app();
    let s = log_in(&a).await;
    let good = send(
        &a,
        upgrade(WS).h("cookie", cookie(&s)).h("origin", ORIGIN_OK),
    )
    .await;
    assert!(reached_the_handler(good.status()), "{}", good.status());
    for (name, r) in [
        ("no origin", upgrade(WS).h("cookie", cookie(&s))),
        (
            "foreign origin",
            upgrade(WS)
                .h("cookie", cookie(&s))
                .h("origin", "https://evil.example"),
        ),
        (
            "null origin",
            upgrade(WS).h("cookie", cookie(&s)).h("origin", "null"),
        ),
        (
            "other port",
            upgrade(WS)
                .h("cookie", cookie(&s))
                .h("origin", "https://nvr.example:444"),
        ),
        (
            "other scheme",
            upgrade(WS)
                .h("cookie", cookie(&s))
                .h("origin", "http://nvr.example"),
        ),
        (
            "two origins",
            upgrade(WS)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK)
                .h("origin", ORIGIN_OK),
        ),
        (
            "same-site fetch metadata",
            upgrade(WS)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK)
                .h("sec-fetch-site", "same-site"),
        ),
        (
            "cross-site fetch metadata",
            upgrade(WS)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK)
                .h("sec-fetch-site", "cross-site"),
        ),
    ] {
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{name}");
    }
    // `Sec-Fetch-Site: same-origin` and `none` are fine, and no CSRF header is needed on an upgrade.
    for site in ["same-origin", "none"] {
        let resp = send(
            &a,
            upgrade(WS)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK)
                .h("sec-fetch-site", site),
        )
        .await;
        assert!(
            reached_the_handler(resp.status()),
            "{site}: {}",
            resp.status()
        );
    }
}

/// The route is documented only as a `GET`; no other method reaches the handler.
#[tokio::test]
async fn only_get_is_a_route_of_the_event_socket() {
    let a = app();
    let bearer = a.viewer_bearer.clone();
    for m in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        let resp = send(&a, req(m.clone(), WS).h("authorization", bearer.clone())).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
    }
}

async fn error_code(resp: Response<Body>) -> String {
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    v["error"].as_str().unwrap_or_default().to_owned()
}

/// The live video WebSocket's route is behind the same layer and the same `Origin` rule (ADR 0008
/// section 6 rule 2, #304): a cookie upgrade with no `Origin` or a foreign one is `403`, an
/// allowed one gets past the layer into the handler.
#[tokio::test]
async fn a_live_ws_cookie_upgrade_requires_an_allowed_origin() {
    const LIVE_WS: &str = "/api/v1/cameras/cam-a/live/ws";
    let a = app();
    let s = log_in(&a).await;
    let rows = [
        ("no origin", upgrade(LIVE_WS).h("cookie", cookie(&s)), None),
        (
            "foreign origin",
            upgrade(LIVE_WS)
                .h("cookie", cookie(&s))
                .h("origin", "https://evil.example"),
            None,
        ),
        (
            "allowed origin",
            upgrade(LIVE_WS)
                .h("cookie", cookie(&s))
                .h("origin", ORIGIN_OK),
            Some(()),
        ),
    ];
    for (name, r, passes) in rows {
        let resp = send(&a, r).await;
        match passes {
            None => assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{name}"),
            Some(()) => assert!(
                reached_the_handler(resp.status()),
                "{name}: {}",
                resp.status()
            ),
        }
    }
}
