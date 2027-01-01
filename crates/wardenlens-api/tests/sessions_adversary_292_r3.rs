//! Round-3 adversarial tests of the session routes (#292, ADR 0009) through the public
//! `router_with_sessions`, at the real Argon2id cost: preferences and CSRF tokens bound to their
//! own user and session, strict preference shapes, `HEAD` on the bootstrap, throttle keying on
//! canonical IPv4-mapped peers and IPv6 /64s, fresh digest-only session ids, password bytes
//! taken literally, and the composition with a loaded UI bundle (#288).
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
use wardenlens_api::{
    CsrfKey, SessionConfig, SessionPorts, UiAssets, UiFile, router_with_sessions,
};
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

fn app_with(fake: Fake, limits: SessionLimits) -> App {
    app_full(fake, config(limits), None)
}

fn app_full(fake: Fake, cfg: SessionConfig, ui: Option<UiAssets>) -> App {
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
    let clock = Arc::new(FakeClock(AtomicI64::new(T0)));
    let dyn_clock: Arc<dyn Clock + Send + Sync> = clock;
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
            clock: dyn_clock,
            ui,
        },
    )
    .unwrap();
    App { app, fake }
}

fn app() -> App {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    app_with(fake, SessionLimits::DEFAULT)
}

struct Req {
    method: Method,
    uri: &'static str,
    peer: String,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    length: Option<String>,
}

fn req(method: Method, uri: &'static str) -> Req {
    Req {
        method,
        uri,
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
    fn peer(mut self, p: impl Into<String>) -> Self {
        self.peer = p.into();
        self
    }
    fn raw(mut self, body: &[u8]) -> Self {
        self.body = body.to_vec();
        self.length = Some(body.len().to_string());
        self.h("content-type", "application/json")
    }
    fn build(self) -> Request<Body> {
        let mut b = Request::builder().method(self.method).uri(self.uri);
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

fn login(user: &str, pw: &str) -> Req {
    let body = serde_json::json!({ "username": user, "password": pw }).to_string();
    req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .raw(body.as_bytes())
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

async fn log_in_from(a: &App, peer: &str) -> Session {
    let resp = send(a, login("alice", PW).peer(peer)).await;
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
    log_in_from(a, LAN).await
}

fn cookie(s: &Session) -> String {
    format!("{COOKIE}={}", s.id)
}

/// The id and CSRF token of a successful login response.
async fn session_of(resp: Response<Body>) -> Session {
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

fn put_prefs_req(cookie_of: &Session, csrf: &str, body: &[u8]) -> Req {
    req(Method::PUT, "/api/v1/me/preferences")
        .h("cookie", cookie(cookie_of))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", csrf.to_owned())
        .raw(body)
}

async fn grid_max(a: &App, s: &Session) -> i64 {
    let resp = send(
        a,
        req(Method::GET, "/api/v1/me/preferences").h("cookie", cookie(s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    v["grid_max"].as_i64().unwrap()
}

async fn error_code(resp: Response<Body>) -> String {
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    v["error"].as_str().unwrap().to_owned()
}

// ---- preferences and CSRF tokens belong to one user and one session ---------------------------

#[tokio::test]
async fn preferences_and_csrf_tokens_are_bound_to_their_own_user_and_session() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    fake.add(2, "bob", &current("bob-synthetic-pw-1"), false);
    let a = app_with(fake, SessionLimits::DEFAULT);
    let alice = log_in(&a).await;
    let alice2 = log_in_from(&a, "192.0.2.11:4000").await;
    let bob = session_of(
        send(
            &a,
            login("bob", "bob-synthetic-pw-1").peer("192.0.2.12:4000"),
        )
        .await,
    )
    .await;
    let default = grid_max(&a, &bob).await;
    let wanted = if default == 3 { 4 } else { 3 };
    let body = format!(r#"{{"grid_max":{wanted}}}"#);

    // Another session's token, of the same user or of another user, is not this session's.
    for (who, csrf) in [
        ("alice's second session", &alice2.csrf),
        ("bob's session", &bob.csrf),
    ] {
        let resp = send(&a, put_prefs_req(&alice, csrf, body.as_bytes())).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{who}");
        assert_eq!(error_code(resp).await, "csrf_failed", "{who}");
    }
    assert_eq!(grid_max(&a, &alice).await, default, "a refused PUT stored");

    // A PUT changes the caller's own preferences, visible from their other session, and nobody else's.
    let resp = send(&a, put_prefs_req(&alice, &alice.csrf, body.as_bytes())).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(grid_max(&a, &alice).await, wanted);
    assert_eq!(grid_max(&a, &alice2).await, wanted);
    assert_eq!(
        grid_max(&a, &bob).await,
        default,
        "bob's preferences changed"
    );
}

#[tokio::test]
async fn preference_bodies_of_the_wrong_shape_are_400_and_store_nothing() {
    let a = app();
    let s = log_in(&a).await;
    let default = grid_max(&a, &s).await;
    let deep = format!(r#"{{"grid_max":{}{}}}"#, "[".repeat(1000), "]".repeat(1000));
    let bodies: Vec<Vec<u8>> = vec![
        br#"{"grid_max":4,"grid_max":5}"#.to_vec(),
        br#"{"grid_max":4,"grid_max":null}"#.to_vec(),
        deep.into_bytes(),
        br#"{"grid_max":{"a":1}}"#.to_vec(),
        br#"{"grid_max":true}"#.to_vec(),
        br#"{"grid_max":"4"}"#.to_vec(),
        br#"{"Grid_max":4}"#.to_vec(),
        br#"{"grid_max":4}garbage"#.to_vec(),
        br#"{"grid_max":4,}"#.to_vec(),
        br#"{"grid_max":04}"#.to_vec(),
        br#"{"grid_max":+4}"#.to_vec(),
        br#"{"grid_max":NaN}"#.to_vec(),
        br#"{"grid_max":4"#.to_vec(),
        b"{\"grid_max\":4}\0".to_vec(),
        b"\xef\xbb\xbf{\"grid_max\":4}".to_vec(),
        b"{\"grid_\xffmax\":4}".to_vec(),
        b"[4]".to_vec(),
        b"null".to_vec(),
        Vec::new(),
    ];
    for b in &bodies {
        let resp = send(&a, put_prefs_req(&s, &s.csrf, b)).await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{}",
            String::from_utf8_lossy(b)
        );
    }
    assert_eq!(grid_max(&a, &s).await, default, "a 400 stored something");
    // Numbers of any spelling that are not an in-range integer are 422, never 400 or 200.
    for b in [
        r#"{"grid_max":1e400}"#,
        r#"{"grid_max":-1e400}"#,
        r#"{"grid_max":1E0}"#,
        r#"{"grid_max":4.0}"#,
        r#"{"grid_max":-0}"#,
        r#"{"grid_max":18446744073709551616}"#,
        r#"{"grid_max":null}"#,
    ] {
        let resp = send(&a, put_prefs_req(&s, &s.csrf, b.as_bytes())).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{b}");
        assert_eq!(error_code(resp).await, "invalid_preferences", "{b}");
    }
    assert_eq!(grid_max(&a, &s).await, default, "a 422 stored something");
}

// ---- HEAD on the bootstrap --------------------------------------------------------------------

#[tokio::test]
async fn head_on_the_bootstrap_needs_a_session_and_never_sets_a_cookie() {
    let a = app();
    let resp = send(&a, req(Method::HEAD, "/api/v1/session")).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(resp.headers()), Vec::<String>::new());
    let s = log_in(&a).await;
    let resp = send(
        &a,
        req(Method::HEAD, "/api/v1/session").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        set_cookies(resp.headers()).is_empty(),
        "HEAD minted a cookie"
    );
    assert_eq!(resp.headers()["cache-control"], "no-store");
    assert_eq!(body_of(resp).await, "", "HEAD carried a body");
    let resp = send(
        &a,
        req(Method::HEAD, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("sec-fetch-site", "cross-site"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---- throttle keying at the route --------------------------------------------------------------

#[tokio::test]
async fn an_ipv4_mapped_peer_shares_the_pair_of_its_ipv4_form() {
    let a = app();
    for i in 0..5 {
        let resp = send(
            &a,
            login("alice", "wrong-password-x").peer("192.0.2.40:1000"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{i}");
    }
    // The same host spelled as an IPv4-mapped IPv6 address, with the right password.
    let resp = send(&a, login("alice", PW).peer("[::ffff:192.0.2.40]:2000")).await;
    assert_eq!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the mapped spelling escaped the pair limit"
    );
    assert_eq!(a.fake.sessions(), 0);
    // Another address is not affected.
    let resp = send(&a, login("alice", PW).peer("192.0.2.41:1000")).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn every_address_of_one_ipv6_64_shares_the_peer_bucket_and_a_neighbour_64_does_not() {
    let a = app();
    for i in 1..=20u32 {
        let peer = format!("[2001:db8:1:2::{i:x}]:5000");
        let resp = send(
            &a,
            req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .raw(br#"{"x":1}"#)
                .peer(peer),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{i}");
    }
    let resp = send(&a, login("alice", PW).peer("[2001:db8:1:2:ffff::99]:5000")).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(resp.headers().contains_key("retry-after"));
    let resp = send(&a, login("alice", PW).peer("[2001:db8:1:3::1]:5000")).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a neighbouring /64 was refused"
    );
}

// ---- session ids: fresh, canonical, digest-only -----------------------------------------------

#[tokio::test]
async fn every_login_mints_a_fresh_id_stored_only_as_its_sha256() {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};
    let a = app();
    let mut ids = std::collections::HashSet::new();
    let mut tokens = std::collections::HashSet::new();
    for i in 0..4u8 {
        let s = log_in_from(&a, &format!("192.0.2.{}:1000", 50 + i)).await;
        assert_eq!(s.id.len(), 43);
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&s.id)
            .unwrap();
        assert_eq!(raw.len(), 32);
        let d: [u8; 32] = Sha256::digest(&raw).into();
        let stored: Vec<[u8; 32]> = a
            .fake
            .with(|db| db.sessions.iter().map(|r| *r.digest.as_bytes()).collect());
        assert!(stored.contains(&d), "the store does not hold sha256(id)");
        assert!(
            !stored.iter().any(|x| x.as_slice() == raw.as_slice()),
            "the store holds the raw id"
        );
        assert_ne!(s.csrf, s.id);
        assert!(ids.insert(s.id), "an id repeated");
        assert!(tokens.insert(s.csrf), "a CSRF token repeated");
    }
    assert_eq!(a.fake.sessions(), 4);
}

// ---- the password is the exact bytes ----------------------------------------------------------

#[tokio::test]
async fn passwords_are_compared_as_exact_bytes_with_no_normalisation() {
    // NFC "é" (U+00E9) with an embedded NUL and an emoji; the stored hash is made from these bytes.
    let pw = "caf\u{e9}-\u{0}-\u{1f512}-synth";
    let fake = Fake::default();
    fake.add(1, "alice", &current(pw), false);
    let a = app_with(fake, SessionLimits::DEFAULT);
    let variants = [
        (
            "NFD spelling",
            "cafe\u{301}-\u{0}-\u{1f512}-synth".to_owned(),
        ),
        ("NUL dropped", "caf\u{e9}--\u{1f512}-synth".to_owned()),
        ("trailing space", format!("{pw} ")),
        ("upper case", pw.to_uppercase()),
    ];
    for (i, (why, v)) in variants.iter().enumerate() {
        let peer = format!("192.0.2.{}:1000", 60 + i);
        let resp = send(&a, login("alice", v).peer(peer)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{why}");
    }
    // JSON escapes are decoded before hashing: the escaped spelling of the same bytes matches.
    let escaped = r#"{"username":"ALICE","password":"café-\u0000-🔒-synth"}"#;
    let resp = send(
        &a,
        req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .raw(escaped.as_bytes())
            .peer("192.0.2.70:1000"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // A lone surrogate is not a string: 400, never a 401 against the dummy.
    let lone = r#"{"username":"alice","password":"\ud83d"}"#;
    let resp = send(
        &a,
        req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .raw(lone.as_bytes())
            .peer("192.0.2.71:1000"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

// ---- composition with a loaded UI bundle (#288) -------------------------------------------------

fn hex(data: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let mut s = String::new();
    for b in Sha256::digest(data) {
        write!(s, "{b:02x}").unwrap();
    }
    s
}

fn ui_bundle() -> UiAssets {
    const INDEX: &[u8] = b"<!doctype html><title>wl</title>";
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schema": 1, "index": "index.html", "openapi_sha256": hex(b"api"),
        "files": [{"name": "index.html", "size": INDEX.len(), "sha256": hex(INDEX)}]
    }))
    .unwrap();
    let files = vec![UiFile {
        name: "index.html".to_owned(),
        raw: axum::body::Bytes::from_static(INDEX),
        gzip: None,
    }];
    UiAssets::new(&manifest, files).unwrap()
}

#[tokio::test]
async fn with_a_ui_bundle_the_session_routes_keep_their_rules_and_headers() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    let mut cfg = config(SessionLimits::DEFAULT);
    cfg.ui_bundle = Some("0123456789abcdef".to_owned());
    let a = app_full(fake, cfg, Some(ui_bundle()));

    // Login refusals still come from the session route, not the UI.
    let resp = send(&a, login("alice", "wrong-password-x")).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let resp = send(&a, login("alice", PW).h("origin", "https://evil.example")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = send(&a, login("alice", PW)).await;
    for h in [
        "content-security-policy",
        "x-content-type-options",
        "referrer-policy",
        "cross-origin-opener-policy",
        "cross-origin-resource-policy",
        "strict-transport-security",
    ] {
        assert!(resp.headers().contains_key(h), "login 200 lacks {h}");
    }
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let s = session_of(resp).await;
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/session").h("cookie", cookie(&s)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    assert_eq!(v["ui_bundle"], "0123456789abcdef");

    // The UI page is served, mints nothing and is not a session route.
    let resp = send(&a, req(Method::GET, "/").h("cookie", cookie(&s))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(set_cookies(resp.headers()), Vec::<String>::new());
    let resp = send(&a, req(Method::POST, "/").h("origin", ORIGIN_OK)).await;
    assert_eq!(set_cookies(resp.headers()), Vec::<String>::new());
    // A session cookie opens the viewer rows (ADR 0009 section 6.2, #293), and an unknown /api
    // path is not the UI.
    for path in ["/api/v1/cameras", "/api/v1/storage"] {
        let resp = send(&a, req(Method::GET, path).h("cookie", cookie(&s))).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
    }
    for path in ["/api/v1/nope", "/api/v1/session/x"] {
        let resp = send(&a, req(Method::GET, path).h("cookie", cookie(&s))).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
        let resp = send(&a, req(Method::GET, path)).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{path} without a cookie"
        );
    }
}
