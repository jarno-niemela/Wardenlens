//! Adversarial tests of the session routes (#292, ADR 0009) through the public
//! `router_with_sessions`, at the real Argon2id cost: enumeration, cookie, CSRF and Origin,
//! transport, body handling, stored-hash bounds, rehash and the composition with #288.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    clippy::struct_field_names,
    reason = "test code"
)]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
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
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Db>>);

impl Fake {
    fn with<R>(&self, f: impl FnOnce(&mut Db) -> R) -> R {
        f(&mut self.0.lock().unwrap())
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
    fn hash_of(&self, name: &str) -> String {
        self.with(|d| {
            d.users
                .iter()
                .find(|u| u.name.as_str() == name)
                .unwrap()
                .password_hash
                .expose()
                .to_owned()
        })
    }
    fn sessions(&self) -> usize {
        self.with(|d| d.sessions.len())
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserStore for Fake {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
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
    async fn flush_last_seen(&self, _: &[SessionUse]) -> Result<(), AuthStoreError> {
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

/// A PHC string for `pw` at `(m, t, p)`, made with the crate directly (an independent oracle).
fn phc(pw: &str, m: u32, t: u32, p: u32) -> String {
    let params = Params::new(m, t, p, Some(32)).unwrap();
    let salt = SaltString::encode_b64(&[7u8; 16]).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(pw.as_bytes(), &salt)
        .unwrap()
        .to_string()
}

fn current(pw: &str) -> String {
    phc(pw, 65_536, 3, 1)
}

// ---- harness --------------------------------------------------------------------------------

struct App {
    app: Router,
    fake: Fake,
    bearer: String,
}

fn config(tls: bool, secure: bool, env: Environment, limits: SessionLimits) -> SessionConfig {
    SessionConfig {
        limits,
        allowed_origins: vec![
            AllowedOrigin::parse_header(ORIGIN_OK).unwrap(),
            AllowedOrigin::parse_header("http://127.0.0.1:8080").unwrap(),
        ],
        secure_origin: secure,
        tls,
        environment: env,
        ui_bundle: None,
        csrf_key: CsrfKey::from_bytes(&[9; 32]),
    }
}

fn app_with(fake: Fake, cfg: SessionConfig) -> App {
    let tokens = Tokens::default();
    let token = Token::generate().unwrap();
    tokens.0.lock().unwrap().insert(
        token.id().as_str().to_owned(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: Role::Admin,
        },
    );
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
            config: cfg,
            clock: Arc::new(FakeClock(AtomicI64::new(T0))),
            ui: None,
        },
    )
    .unwrap();
    App {
        app,
        fake,
        bearer: format!("Bearer {}", token.expose()),
    }
}

fn app() -> App {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    app_with(
        fake,
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    )
}

struct Req {
    method: Method,
    uri: &'static str,
    peer: Option<&'static str>,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    length: bool,
}

fn req(method: Method, uri: &'static str) -> Req {
    Req {
        method,
        uri,
        peer: Some(LAN),
        headers: Vec::new(),
        body: Vec::new(),
        length: false,
    }
}

impl Req {
    fn h(mut self, k: &'static str, v: impl Into<String>) -> Self {
        self.headers.push((k, v.into()));
        self
    }
    fn peer(mut self, p: Option<&'static str>) -> Self {
        self.peer = p;
        self
    }
    fn raw(mut self, body: &[u8]) -> Self {
        self.body = body.to_vec();
        self.length = true;
        self.h("content-type", "application/json")
    }
    fn build(self) -> Request<Body> {
        let mut b = Request::builder().method(self.method).uri(self.uri);
        for (k, v) in &self.headers {
            b = b.header(*k, v);
        }
        if self.length {
            b = b.header(CONTENT_LENGTH, self.body.len());
        }
        let mut r = b.body(Body::from(self.body)).unwrap();
        if let Some(p) = self.peer {
            let addr: SocketAddr = p.parse().unwrap();
            r.extensions_mut().insert(ConnectInfo(addr));
        }
        r
    }
}

fn login_body(user: &str, pw: &str) -> String {
    serde_json::json!({ "username": user, "password": pw }).to_string()
}

fn login(user: &str, pw: &str) -> Req {
    req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .raw(login_body(user, pw).as_bytes())
}

async fn send(a: &App, r: Req) -> Response<Body> {
    a.app.clone().oneshot(r.build()).await.unwrap()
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

struct Session {
    id: String,
    csrf: String,
}

async fn log_in(a: &App, user: &str, pw: &str) -> Session {
    let resp = send(a, login(user, pw)).await;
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

fn cookie(s: &Session) -> String {
    format!("{COOKIE}={}", s.id)
}

/// Status, every header except `date`, and the body.
async fn shape(resp: Response<Body>) -> (StatusCode, Vec<(String, String)>, String) {
    let status = resp.status();
    let mut headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .filter(|(k, _)| k.as_str() != "date")
        .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()))
        .collect();
    headers.sort();
    (status, headers, body_of(resp).await)
}

// ---- enumeration ----------------------------------------------------------------------------

/// Every failure cause of ADR 0009 section 2.5 is the same answer, byte for byte.
#[tokio::test]
async fn every_login_failure_cause_is_byte_identical_through_the_full_router() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    fake.add(2, "bob", &current(PW), true);
    fake.add(3, "carol", &phc(PW, 131_073, 1, 1), false);
    fake.add(
        4,
        "dave",
        &phc(PW, 65_536, 3, 1).replace("argon2id", "argon2i"),
        false,
    );
    let a = app_with(
        fake,
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    );
    let long = "x".repeat(300);
    let cases: Vec<(&str, String)> = vec![
        ("alice", "wrong-password-123".to_owned()),
        ("nobody", PW.to_owned()),
        ("bob", PW.to_owned()),
        ("carol", PW.to_owned()),
        ("dave", PW.to_owned()),
        ("alice", long),
        ("Not A Name!", PW.to_owned()),
        ("", PW.to_owned()),
        ("alice", String::new()),
    ];
    let mut first = None;
    // Each from its own peer so the pair and peer scopes never refuse.
    let peers = [
        "192.0.2.1:1",
        "192.0.2.2:1",
        "192.0.2.3:1",
        "192.0.2.4:1",
        "192.0.2.5:1",
        "192.0.2.6:1",
        "192.0.2.7:1",
        "192.0.2.8:1",
        "192.0.2.9:1",
    ];
    for ((user, pw), peer) in cases.iter().zip(peers) {
        let resp = send(&a, login(user, pw).peer(Some(peer))).await;
        let got = shape(resp).await;
        assert_eq!(got.0, StatusCode::UNAUTHORIZED, "{user}");
        match &first {
            None => first = Some(got),
            Some(f) => assert_eq!(&got, f, "{user} differs"),
        }
    }
}

/// Equal-work ratio (TEST-8): the dummy path costs what a real verification costs.
#[tokio::test]
async fn unknown_disabled_and_wrong_password_cost_about_the_same() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    fake.add(2, "bob", &current(PW), true);
    let a = app_with(
        fake,
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    );
    let mut n = 0u32;
    let mut time = |user: &'static str| {
        n += 1;
        let peer: &'static str = Box::leak(format!("198.51.100.{n}:1").into_boxed_str());
        let r = login(user, "wrong-password-123").peer(Some(peer));
        let app = a.app.clone();
        async move {
            let t = std::time::Instant::now();
            let resp = app.oneshot(r.build()).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
            t.elapsed().as_secs_f64()
        }
    };
    // #461: min of 5 alternating samples, 1 ms floor, TEST-5(c) (ruled edit)
    // Each round samples the three kinds back to back, so host load hits all alike; each kind is
    // reduced to its minimum over at least 5 rounds. The 0.5..2.0 bound is unchanged. Under heavy
    // load a calm window is rare and a fixed-size minimum can miss it on one side (seen in a
    // stress run); so after 5 rounds, rounds continue (up to 20) only while a ratio is out of
    // bounds. More samples only lower each minimum, and a kind that really does more or less
    // work than the reference stays out of bounds in every sample.
    let mut wrong = Vec::new();
    let mut unknown = Vec::new();
    let mut disabled = Vec::new();
    // The order is reversed on odd rounds so a fixed order cannot lock phase with other load.
    let min = |v: &[f64]| v.iter().copied().fold(f64::INFINITY, f64::min).max(0.001);
    for round in 0..20 {
        if round >= 5 {
            let w = min(&wrong);
            if [min(&unknown), min(&disabled)]
                .iter()
                .all(|x| (0.5..2.0).contains(&(x / w)))
            {
                break;
            }
        }
        let mut kinds = ["alice", "nobody", "bob"];
        if round % 2 == 1 {
            kinds.reverse();
        }
        for kind in kinds {
            let el = time(kind).await;
            match kind {
                "alice" => wrong.push(el),
                "nobody" => unknown.push(el),
                _ => disabled.push(el),
            }
        }
    }
    let (w, u, d) = (min(&wrong), min(&unknown), min(&disabled));
    for (name, x) in [("unknown", u), ("disabled", d)] {
        let ratio = x / w;
        assert!(
            (0.5..2.0).contains(&ratio),
            "{name} {x:.3}s vs wrong password {w:.3}s"
        );
    }
}

// ---- stored hash bounds and rehash ----------------------------------------------------------

/// The bounds of section 2.4 are inclusive: m = 128 MiB, t = 10, p = 4 still verifies, and one
/// above any of them is refused even with the right password.
#[tokio::test]
async fn stored_hash_bounds_are_inclusive_and_one_above_is_refused() {
    let rows: [(&str, u32, u32, u32, StatusCode); 4] = [
        ("edge", 131_072, 1, 4, StatusCode::OK),
        ("t10", 8_192, 10, 1, StatusCode::OK),
        ("toomuchm", 131_080, 1, 1, StatusCode::UNAUTHORIZED),
        ("toomuchp", 8_192, 1, 5, StatusCode::UNAUTHORIZED),
    ];
    let fake = Fake::default();
    for (i, (name, m, t, p, _)) in rows.iter().enumerate() {
        fake.add(
            i64::try_from(i).unwrap() + 1,
            name,
            &phc(PW, *m, *t, *p),
            false,
        );
    }
    fake.add(9, "toomucht", &phc(PW, 8_192, 11, 1), false);
    let a = app_with(
        fake,
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    );
    for (name, _, _, _, want) in rows {
        let got = send(&a, login(name, PW)).await.status();
        assert_eq!(got, want, "{name}");
    }
    let got = send(&a, login("toomucht", PW)).await.status();
    assert_eq!(got, StatusCode::UNAUTHORIZED, "t = 11");
}

/// A legacy hash is rewritten at the current parameters on login; the timestamp is kept and an
/// existing session of the same user survives.
#[tokio::test]
async fn a_legacy_hash_is_rehashed_to_the_current_parameters_and_other_sessions_survive() {
    let fake = Fake::default();
    fake.add(1, "alice", &phc(PW, 32_768, 2, 1), false);
    let a = app_with(
        fake.clone(),
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    );
    let first = log_in(&a, "alice", PW).await;
    let after = fake.hash_of("alice");
    assert!(
        after.starts_with("$argon2id$v=19$m=65536,t=3,p=1$"),
        "{after}"
    );
    let second = log_in(&a, "alice", PW).await;
    assert_ne!(first.id, second.id);
    assert_eq!(fake.sessions(), 2);
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/session").h("cookie", cookie(&first)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

/// A password of exactly 256 bytes is checked; 257 bytes whose first 256 are right is not a
/// match (it must not be truncated into one).
#[tokio::test]
async fn the_password_cap_is_exact_and_never_truncates_into_a_match() {
    let pw256 = "p".repeat(256);
    let fake = Fake::default();
    fake.add(1, "alice", &current(&pw256), false);
    let a = app_with(
        fake,
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    );
    // #461: bounded retry on a capacity 503 under host load (ruled edit)
    // Only a 503 with `Retry-After` (hash capacity or deadline under load) is retried, at most 4
    // attempts in all; the final status is still asserted exactly (200 for 256 bytes, 401 for 257).
    let retry = async |pw: &str| {
        let mut status = StatusCode::SERVICE_UNAVAILABLE;
        for _ in 0..4 {
            let resp = send(&a, login("alice", pw)).await;
            status = resp.status();
            if status != StatusCode::SERVICE_UNAVAILABLE
                || !resp.headers().contains_key("retry-after")
            {
                break;
            }
        }
        status
    };
    assert_eq!(retry(&pw256).await, StatusCode::OK);
    let pw257 = format!("{pw256}p");
    assert_eq!(retry(&pw257).await, StatusCode::UNAUTHORIZED);
}

// ---- cookie ---------------------------------------------------------------------------------

#[tokio::test]
async fn the_cookie_is_exactly_the_adr_value_for_every_name_and_max_age_follows_the_limit() {
    let limits = SessionLimits::new(600, 3600).unwrap();
    let rows = [
        (
            true,
            Environment::Production,
            "__Host-wl_session",
            " Secure;",
        ),
        (
            true,
            Environment::Staging,
            "__Host-wl_staging_session",
            " Secure;",
        ),
        (false, Environment::Production, "wl_session", ""),
        (false, Environment::Staging, "wl_staging_session", ""),
    ];
    for (secure, env, name, sec) in rows {
        let fake = Fake::default();
        fake.add(1, "alice", &current(PW), false);
        let a = app_with(fake, config(true, secure, env, limits));
        let resp = send(&a, login("alice", PW)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let c = set_cookies(resp.headers());
        assert_eq!(c.len(), 1, "{c:?}");
        let (pair, attrs) = c[0].split_once(';').unwrap();
        let (n, v) = pair.split_once('=').unwrap();
        assert_eq!(n, name);
        assert_eq!(v.len(), 43);
        assert_eq!(
            format!(";{attrs}"),
            format!("; Path=/;{sec} HttpOnly; SameSite=Strict; Max-Age=3600")
        );
    }
}

/// HTTP/2 crumbs: our cookie in its own field beside another field is read; the same cookie
/// in two fields is no credential and clears nothing.
#[tokio::test]
async fn cookie_crumbs_are_joined_and_a_duplicate_across_fields_is_no_credential() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    let ok = send(
        &a,
        req(Method::GET, "/api/v1/session")
            .h("cookie", "other=1")
            .h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);
    let dup = send(
        &a,
        req(Method::GET, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(dup.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(dup.headers()), Vec::<String>::new());
}

/// Fixation: a login that presents a live session revokes it; a duplicate revokes none.
#[tokio::test]
async fn a_login_revokes_the_presented_session() {
    let a = app();
    let old = log_in(&a, "alice", PW).await;
    let resp = send(&a, login("alice", PW).h("cookie", cookie(&old))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let gone = send(
        &a,
        req(Method::GET, "/api/v1/session").h("cookie", cookie(&old)),
    )
    .await;
    assert_eq!(gone.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(a.fake.sessions(), 1);
}

/// Section 4.1: with an `Authorization` header the cookie is never considered, even when the
/// bearer token is valid for the token API. A valid token on the session-only bootstrap row is a
/// `403` (section 6.1 step 3, 6.3, #293), not a session and not a `401`.
#[tokio::test]
async fn a_valid_bearer_token_beside_a_cookie_is_not_a_session() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("authorization", a.bearer.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---- Origin, Sec-Fetch-Site and CSRF on unsafe routes ---------------------------------------

/// Header sets that must be refused on every unsafe session route, with the session intact.
fn bad_unsafe_headers(
    s: &Session,
    other_csrf: &str,
) -> Vec<(&'static str, Vec<(&'static str, String)>)> {
    let c = cookie(s);
    let ok_csrf = s.csrf.clone();
    let base = |extra: Vec<(&'static str, String)>| {
        let mut v = vec![("cookie", c.clone())];
        v.extend(extra);
        v
    };
    vec![
        (
            "no origin",
            base(vec![("x-wardenlens-csrf", ok_csrf.clone())]),
        ),
        (
            "null origin",
            base(vec![
                ("origin", "null".to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "two origins",
            base(vec![
                ("origin", ORIGIN_OK.to_owned()),
                ("origin", ORIGIN_OK.to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "other port",
            base(vec![
                ("origin", "https://nvr.example:8443".to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "http scheme",
            base(vec![
                ("origin", "http://nvr.example".to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "trailing slash",
            base(vec![
                ("origin", "https://nvr.example/".to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "suffix host",
            base(vec![
                ("origin", "https://nvr.example.evil".to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "same-site",
            base(vec![
                ("origin", ORIGIN_OK.to_owned()),
                ("sec-fetch-site", "same-site".to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "two fetch sites",
            base(vec![
                ("origin", ORIGIN_OK.to_owned()),
                ("sec-fetch-site", "same-origin".to_owned()),
                ("sec-fetch-site", "cross-site".to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        ("no csrf", base(vec![("origin", ORIGIN_OK.to_owned())])),
        (
            "other session's csrf",
            base(vec![
                ("origin", ORIGIN_OK.to_owned()),
                ("x-wardenlens-csrf", other_csrf.to_owned()),
            ]),
        ),
        (
            "two csrf headers",
            base(vec![
                ("origin", ORIGIN_OK.to_owned()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
                ("x-wardenlens-csrf", ok_csrf.clone()),
            ]),
        ),
        (
            "padded csrf",
            base(vec![
                ("origin", ORIGIN_OK.to_owned()),
                ("x-wardenlens-csrf", format!("{ok_csrf}=")),
            ]),
        ),
        (
            "standard alphabet csrf",
            base(vec![
                ("origin", ORIGIN_OK.to_owned()),
                (
                    "x-wardenlens-csrf",
                    ok_csrf.replace('-', "+").replace('_', "/"),
                ),
            ]),
        ),
    ]
}

#[tokio::test]
async fn unsafe_session_routes_refuse_every_origin_fetch_site_and_csrf_bypass() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    let other = log_in(&a, "alice", PW).await;
    let routes: [(Method, &'static str, &[u8]); 2] = [
        (Method::DELETE, "/api/v1/session", b""),
        (Method::PUT, "/api/v1/me/preferences", br#"{"grid_max":4}"#),
    ];
    for (case, headers) in bad_unsafe_headers(&s, &other.csrf) {
        // A standard-alphabet variant equal to the original is not a test of anything.
        if case == "standard alphabet csrf" && !s.csrf.contains(['-', '_']) {
            continue;
        }
        for (method, uri, body) in &routes {
            let mut r = req(method.clone(), uri).raw(body);
            for (k, v) in &headers {
                r = r.h(k, v.clone());
            }
            let resp = send(&a, r).await;
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "{case} {method} {uri}"
            );
        }
    }
    // The session is intact and the preferences unchanged.
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/me/preferences").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    assert_eq!(
        v["grid_max"].as_u64().unwrap(),
        u64::from(UiPreferences::default().grid_max())
    );
}

/// The accepted spellings of the one allowed origin, and `none` for `Sec-Fetch-Site`.
#[tokio::test]
async fn equivalent_origin_spellings_are_accepted_on_an_unsafe_route() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for origin in [
        "https://nvr.example",
        "HTTPS://NVR.EXAMPLE",
        "https://nvr.example:443",
    ] {
        for site in [None, Some("same-origin"), Some("none")] {
            let mut r = req(Method::PUT, "/api/v1/me/preferences")
                .raw(br#"{"grid_max":5}"#)
                .h("cookie", cookie(&s))
                .h("origin", origin)
                .h("x-wardenlens-csrf", s.csrf.clone());
            if let Some(site) = site {
                r = r.h("sec-fetch-site", site);
            }
            assert_eq!(
                send(&a, r).await.status(),
                StatusCode::OK,
                "{origin} {site:?}"
            );
        }
    }
}

/// The login is the login-CSRF defence: the same Origin table applies to it.
#[tokio::test]
async fn the_login_refuses_every_bad_origin_before_any_work() {
    let a = app();
    for (case, origins) in [
        ("none", vec![]),
        ("null", vec!["null"]),
        ("two", vec![ORIGIN_OK, ORIGIN_OK]),
        ("port", vec!["https://nvr.example:444"]),
        ("path", vec!["https://nvr.example/x"]),
        ("userinfo", vec!["https://a@nvr.example"]),
        (
            "comma list",
            vec!["https://nvr.example, https://evil.example"],
        ),
    ] {
        let mut r = req(Method::POST, "/api/v1/session").raw(login_body("alice", PW).as_bytes());
        for o in origins {
            r = r.h("origin", o);
        }
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{case}");
        assert!(set_cookies(resp.headers()).is_empty(), "{case}");
    }
    assert_eq!(a.fake.sessions(), 0);
}

// ---- transport ------------------------------------------------------------------------------

#[tokio::test]
async fn plain_http_login_is_refused_off_loopback_whatever_the_spelling() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    let a = app_with(
        fake,
        config(
            false,
            false,
            Environment::Production,
            SessionLimits::DEFAULT,
        ),
    );
    let rows: [(Option<&'static str>, StatusCode); 7] = [
        (Some("192.0.2.1:1"), StatusCode::FORBIDDEN),
        (Some("[::ffff:192.0.2.1]:1"), StatusCode::FORBIDDEN),
        (Some("[2001:db8::1]:1"), StatusCode::FORBIDDEN),
        (Some("[::]:1"), StatusCode::FORBIDDEN),
        (None, StatusCode::FORBIDDEN),
        (Some("[::ffff:127.0.0.1]:1"), StatusCode::OK),
        (Some("[::1]:1"), StatusCode::OK),
    ];
    for (peer, want) in rows {
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", "http://127.0.0.1:8080")
            .raw(login_body("alice", PW).as_bytes())
            .peer(peer);
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), want, "{peer:?}");
        if want == StatusCode::FORBIDDEN {
            assert!(
                body_of(resp).await.contains("insecure_transport"),
                "{peer:?}"
            );
        }
    }
}

// ---- body handling --------------------------------------------------------------------------

#[tokio::test]
async fn malformed_login_bodies_are_400_and_never_a_session() {
    let a = app();
    let bodies: [&[u8]; 12] = [
        br#"{"username":"alice","username":"alice","password":"synthetic-pass-12"}"#,
        br#"{"username":"alice","password":"synthetic-pass-12","password":"synthetic-pass-12"}"#,
        br#"{"username":"alice","password":"synthetic-pass-12"} x"#,
        br#"["alice","synthetic-pass-12"]"#,
        br#"{"username":"alice"}"#,
        br#"{"username":"alice","password":null}"#,
        br#"{"username":"alice","password":12}"#,
        br#"{"username":"alice","password":"synthetic-pass-12","extra":1}"#,
        b"\xef\xbb\xbf{\"username\":\"alice\",\"password\":\"synthetic-pass-12\"}",
        b"{\"username\":\"alice\",\"password\":\"synthetic-pass-\xff\"}",
        br#"{"username":"alice","password":"\ud800"}"#,
        b"",
    ];
    for (i, b) in bodies.iter().enumerate() {
        let peer: &'static str = Box::leak(format!("203.0.113.{}:1", i + 1).into_boxed_str());
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .raw(b)
            .peer(Some(peer));
        let resp = send(&a, r).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "body {i}");
    }
    assert_eq!(a.fake.sessions(), 0);
}

#[tokio::test]
async fn a_body_of_exactly_4096_bytes_is_read_and_4097_declared_is_413() {
    let a = app();
    let base = login_body("alice", PW);
    let mut exact = base.clone().into_bytes();
    exact.resize(4096, b' ');
    let resp = send(
        &a,
        req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .raw(&exact),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut over = base.into_bytes();
    over.resize(4097, b' ');
    let resp = send(
        &a,
        req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .raw(&over),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

// ---- throttle -------------------------------------------------------------------------------

/// Five wrong passwords for a pair, then the pair is refused even with the right password;
/// another peer still logs in.
#[tokio::test]
async fn the_pair_limit_is_five_and_holds_for_the_right_password_too() {
    let a = app();
    for i in 0..5 {
        let got = send(&a, login("alice", "wrong-password-123"))
            .await
            .status();
        assert_eq!(got, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    let resp = send(&a, login("ALICE", PW)).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    let ra: u64 = resp.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=900).contains(&ra), "{ra}");
    assert!(body_of(resp).await.contains("too_many_attempts"));
    let other = send(&a, login("alice", PW).peer(Some("192.0.2.99:1"))).await;
    assert_eq!(other.status(), StatusCode::OK);
}

// ---- preferences ----------------------------------------------------------------------------

async fn put_prefs(a: &App, s: &Session, body: &[u8]) -> StatusCode {
    let r = req(Method::PUT, "/api/v1/me/preferences")
        .raw(body)
        .h("cookie", cookie(s))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone());
    send(a, r).await.status()
}

#[tokio::test]
async fn out_of_range_preferences_of_any_magnitude_are_422() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for body in [
        r#"{"grid_max":0}"#,
        r#"{"grid_max":17}"#,
        r#"{"grid_max":-1}"#,
        r#"{"grid_max":256}"#,
        r#"{"tile_min_width":159}"#,
        r#"{"recap_speed":9}"#,
        r#"{"grid_max":9223372036854775808}"#,
        r#"{"grid_max":18446744073709551616}"#,
        r#"{"grid_max":-9223372036854775809}"#,
    ] {
        assert_eq!(
            put_prefs(&a, &s, body.as_bytes()).await,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
    }
}

#[tokio::test]
async fn preference_shapes_that_are_not_numbers_are_400() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for body in [
        r#"{"grid_max":"4"}"#,
        r#"{"grid_max":4,"grid_max":5}"#,
        r#"{"theme":"dark"}"#,
        r"[4]",
        r#"{"grid_max":true}"#,
    ] {
        assert_eq!(
            put_prefs(&a, &s, body.as_bytes()).await,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
}

/// RUSTSEC-2026-0649 (#565): `serde_json`'s private `RawValue` marker key must be only an
/// ordinary key or an object here (`400`), never a way to smuggle a second value into a `Slot`.
#[tokio::test]
async fn the_serde_json_private_rawvalue_key_is_400_in_every_position() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for body in [
        r#"{"$serde_json::private::RawValue":"4"}"#,
        r#"{"$serde_json::private::RawValue":4}"#,
        r#"{"grid_max":{"$serde_json::private::RawValue":"4"}}"#,
        r#"{"grid_max":{"$serde_json::private::RawValue":"4, \"recap_speed\": 9"}}"#,
        r#"{"grid_max":4,"$serde_json::private::RawValue":"4"}"#,
    ] {
        assert_eq!(
            put_prefs(&a, &s, body.as_bytes()).await,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
}

/// #565 adversary: an escaped spelling of the `RawValue` marker key is still only a key (top
/// level: unknown, `400`) or an object value (`400`), never a raw value.
#[tokio::test]
async fn an_escaped_rawvalue_marker_key_is_400() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for body in [
        r#"{"$serde_json::private::RawValue":"4"}"#,
        r#"{"grid_max":{"$serde_json::private::RawValue":"4"}}"#,
        r#"{"grid_max":{"$serde_json::private::RawValue":"4"}}"#,
        r#"{"grid_max":[{"$serde_json::private::RawValue":"4"}]}"#,
        r#"{"grid_max":4,"grid_max":{"$serde_json::private::RawValue":"5"}}"#,
    ] {
        assert_eq!(
            put_prefs(&a, &s, body.as_bytes()).await,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
}

/// #565 adversary: `serde_json` 1.0.157 refuses a `RawValue` with surrounding whitespace; the
/// route's numbers wrapped in every JSON whitespace (and CRLF) must still save (`200`).
#[tokio::test]
async fn whitespace_around_a_preference_number_still_saves() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for body in [
        "{\"grid_max\": 4 }",
        "{\"grid_max\":\r\n4\r\n}",
        "{\"grid_max\":\t4\t,\"recap_speed\" : 2 }",
        " \n{ \"grid_max\" :\n\n4 } \r\n",
        "{\"grid_max\":-0}",
        "{\"grid_max\":null }",
    ] {
        let want = if body.contains("null") || body.contains("-0") {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::OK
        };
        assert_eq!(put_prefs(&a, &s, body.as_bytes()).await, want, "{body:?}");
    }
}

// ---- composition with #288 ------------------------------------------------------------------

/// Every session-route answer, including the framework's 405 and the body-limit 413, carries
/// the ADR 0010 header set and `no-store`.
#[tokio::test]
async fn every_session_route_answer_carries_the_header_set() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    let cases: Vec<(&str, Req)> = vec![
        ("login ok", login("alice", PW).peer(Some("192.0.2.77:1"))),
        (
            "login 401",
            login("alice", "nope-nope-nope").peer(Some("192.0.2.78:1")),
        ),
        ("login 403", req(Method::POST, "/api/v1/session").raw(b"{}")),
        (
            "login 415",
            req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .h("content-type", "text/plain")
                .h("content-length", "2"),
        ),
        ("patch 405", req(Method::PATCH, "/api/v1/session")),
        (
            "prefs post 405",
            req(Method::POST, "/api/v1/me/preferences"),
        ),
        ("get 401", req(Method::GET, "/api/v1/session")),
        (
            "get 200",
            req(Method::GET, "/api/v1/session").h("cookie", cookie(&s)),
        ),
        (
            "prefs 200",
            req(Method::GET, "/api/v1/me/preferences").h("cookie", cookie(&s)),
        ),
        (
            "huge 413",
            req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .raw(&vec![b' '; 70_000]),
        ),
    ];
    for (case, r) in cases {
        let resp = send(&a, r).await;
        let h = resp.headers();
        for name in [
            "content-security-policy",
            "x-content-type-options",
            "referrer-policy",
            "cross-origin-opener-policy",
            "cross-origin-resource-policy",
            "strict-transport-security",
        ] {
            assert!(
                h.contains_key(name),
                "{case}: {name} missing ({})",
                resp.status()
            );
        }
        assert_eq!(h["cache-control"], "no-store", "{case}");
        assert!(!h.contains_key("access-control-allow-origin"), "{case}");
    }
}

/// A session cookie opens the viewer rows of the route table and nothing else (ADR 0009 section
/// 6.2, #293, which supersedes the interim #292 rule that a cookie opened no token route): an
/// unknown path is 404 with a cookie (once authenticated) and 401 without one; the viewer rows
/// give 200 with a cookie and 401 without.
#[tokio::test]
async fn a_session_cookie_opens_only_the_viewer_routes() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for uri in ["/api/v1/cameras", "/api/v1/storage", "/api/v1/openapi.json"] {
        let resp = send(&a, req(Method::GET, uri).h("cookie", cookie(&s))).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        let resp = send(&a, req(Method::GET, uri)).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{uri} without a cookie"
        );
    }
    // Not a route: 401 without a credential, 404 once authenticated (ADR 0009 section 6.1).
    for uri in ["/api/v1/session/", "/api/v1/me", "/api/v1/me/preferences/x"] {
        let resp = send(&a, req(Method::GET, uri).h("cookie", cookie(&s))).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
        let resp = send(&a, req(Method::GET, uri)).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{uri} without a cookie"
        );
    }
}

// ---- trace output through the full layer stack (SEC-6) ---------------------------------------

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

fn capture() -> &'static Capture {
    static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
    CAPTURE.get_or_init(|| {
        let c = Capture::default();
        let sub = tracing_subscriber::fmt()
            .with_writer(c.clone())
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let _ = tracing::subscriber::set_global_default(sub);
        c
    })
}

fn captured() -> String {
    String::from_utf8_lossy(&capture().0.lock().unwrap()).into_owned()
}

/// The in-crate SEC-6 test runs the bare session routes; this one runs the whole stack (the
/// trace layer logs request headers at debug), with every secret and the name in clear.
#[tokio::test]
async fn no_password_session_id_or_clear_name_reaches_the_trace_output_of_the_full_stack() {
    capture();
    let pw = "sentinel-pass-Zx81-correct";
    let fake = Fake::default();
    fake.add(1, "sentinelname", &current(pw), false);
    let a = app_with(
        fake,
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    );
    let s = log_in(&a, "sentinelname", pw).await;
    let wrong = "sentinel-pass-Zx81-wrong";
    for i in 0..7 {
        let peer: &'static str = Box::leak(format!("192.0.2.{}:1", 150 + i).into_boxed_str());
        send(&a, login("SentinelName", wrong).peer(Some(peer))).await;
    }
    send(
        &a,
        req(Method::GET, "/api/v1/session").h("cookie", cookie(&s)),
    )
    .await;
    send(
        &a,
        req(Method::DELETE, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone()),
    )
    .await;
    let out = captured();
    assert!(out.contains("started processing request"), "no capture");
    for secret in [pw, wrong, s.id.as_str(), "sentinelname", "SentinelName"] {
        assert!(!out.contains(secret), "{secret} reached the trace output");
    }
}

/// ADR 0009 section 3.7 (#293 owns the sensitive marking): the CSRF token in a log line.
#[tokio::test]
async fn the_csrf_token_does_not_reach_the_trace_output() {
    capture();
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    send(
        &a,
        req(Method::DELETE, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone()),
    )
    .await;
    assert!(
        !captured().contains(&s.csrf),
        "the CSRF token reached the trace output"
    );
}

/// ADR 0009 section 4.2: `Origin`, when present, must be in the set on any method; and
/// `Sec-Fetch-Site` on any cookie request must be `same-origin` or `none`.
#[tokio::test]
async fn cookie_gets_refuse_a_foreign_origin_and_a_cross_site_fetch() {
    let a = app();
    let s = log_in(&a, "alice", PW).await;
    for uri in ["/api/v1/session", "/api/v1/me/preferences"] {
        for (k, v) in [
            ("origin", "https://evil.example"),
            ("origin", "null"),
            ("sec-fetch-site", "same-site"),
        ] {
            let resp = send(&a, req(Method::GET, uri).h("cookie", cookie(&s)).h(k, v)).await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri} {k}: {v}");
        }
    }
}

/// The bootstrap never carries the session id itself (only its cookie does).
#[tokio::test]
async fn the_bootstrap_body_never_carries_the_session_id() {
    let a = app();
    let resp = send(&a, login("alice", PW)).await;
    let c = set_cookies(resp.headers()).remove(0);
    let id = c
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let body = body_of(resp).await;
    assert!(!body.contains(&id), "{body}");
}

/// Reserve-then-commit: twelve concurrent wrong passwords from one peer for one name never get
/// more than the pair limit of 5 verified answers; the rest are 429 or a queue-full 503.
#[tokio::test]
async fn concurrent_wrong_passwords_from_one_peer_never_exceed_the_pair_limit() {
    let a = app();
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let app = a.app.clone();
        let r = login("alice", "wrong-password-123").build();
        set.spawn(async move { app.oneshot(r).await.unwrap().status() });
    }
    let mut verified = 0;
    while let Some(s) = set.join_next().await {
        let s = s.unwrap();
        assert!(
            [
                StatusCode::UNAUTHORIZED,
                StatusCode::TOO_MANY_REQUESTS,
                StatusCode::SERVICE_UNAVAILABLE
            ]
            .contains(&s),
            "{s}"
        );
        if s == StatusCode::UNAUTHORIZED {
            verified += 1;
        }
    }
    assert!(verified <= 5, "{verified} verified answers");
    // And the pair is now refused even with the right password.
    let after = send(&a, login("alice", PW)).await.status();
    assert!(
        verified < 5 || after == StatusCode::TOO_MANY_REQUESTS,
        "{after}"
    );
}

/// ADR 0009 sections 2.4 and 2.5: a stored hash that cannot be verified (here: a PHC string
/// with no hash part, no salt, or a salt under Argon2's 8-byte minimum) is "unparsable" and must
/// still cost one Argon2id verification, like a wrong password. Equal-work ratio (TEST-8).
#[tokio::test]
async fn an_unverifiable_stored_hash_still_costs_one_full_verification() {
    let good = current(PW);
    // `$argon2id$v=19$m=65536,t=3,p=1$<salt>$<hash>`
    let mut parts = good.rsplitn(3, '$');
    let _hash = parts.next().unwrap();
    let _salt = parts.next().unwrap();
    let prefix = parts.next().unwrap().to_owned();
    let with_salt = good.rsplit_once('$').unwrap().0.to_owned();
    let short_salt = format!("{prefix}$c2FsdA${}", good.rsplit_once('$').unwrap().1);
    let fake = Fake::default();
    fake.add(1, "alice", &good, false);
    fake.add(2, "nohash", &with_salt, false);
    fake.add(3, "nosalt", &prefix, false);
    fake.add(4, "shortsalt", &short_salt, false);
    let a = app_with(
        fake,
        config(true, true, Environment::Production, SessionLimits::DEFAULT),
    );
    let mut n = 0u32;
    let mut time = |user: &'static str| {
        n += 1;
        let peer: &'static str = Box::leak(format!("198.51.100.{}:1", 100 + n).into_boxed_str());
        let r = login(user, PW).peer(Some(peer));
        let app = a.app.clone();
        async move {
            let t = std::time::Instant::now();
            let resp = app.oneshot(r.build()).await.unwrap();
            let el = t.elapsed().as_secs_f64();
            (resp.status(), el)
        }
    };
    // #461: min of 5 alternating samples, 1 ms floor, TEST-5(c) (ruled edit)
    // The reference (a wrong password against a real hash) is sampled alternately with each
    // user, so host load hits both sides alike; each side is its minimum over 5 samples. The
    // 0.5 bound is unchanged. A stress run saw one user's minimum at half the reference's because
    // no calm window fell on the reference side; so after 5 rounds, rounds continue (up to 20)
    // only while the ratio is at or under the bound. A user that really does no Argon2 work
    // stays under it in every sample.
    let min = |v: &[f64]| v.iter().copied().fold(f64::INFINITY, f64::min).max(0.001);
    let mut k = 0u32;
    let mut cheap = Vec::new();
    for user in ["nohash", "nosalt", "shortsalt"] {
        let mut wrong = Vec::new();
        let mut v = Vec::new();
        for round in 0..20 {
            if round >= 5 && min(&v) / min(&wrong) > 0.5 {
                break;
            }
            // The order alternates per round so a fixed order cannot lock phase with other load.
            for reference_first in [round % 2 == 0, round % 2 != 0] {
                if reference_first {
                    k += 1;
                    let peer: &'static str =
                        Box::leak(format!("198.51.100.{}:1", 170 + k).into_boxed_str());
                    let r = login("alice", "wrong-password-123").peer(Some(peer));
                    let t = std::time::Instant::now();
                    let resp = a.app.clone().oneshot(r.build()).await.unwrap();
                    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
                    wrong.push(t.elapsed().as_secs_f64());
                } else {
                    let (status, el) = time(user).await;
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "{user}");
                    v.push(el);
                }
            }
        }
        let (w, x) = (min(&wrong), min(&v));
        if x / w <= 0.5 {
            cheap.push(format!(
                "{user}: {:.1} ms vs wrong password {:.1} ms",
                x * 1000.0,
                w * 1000.0
            ));
        }
    }
    assert!(cheap.is_empty(), "no Argon2 work was done for {cheap:?}");
}
