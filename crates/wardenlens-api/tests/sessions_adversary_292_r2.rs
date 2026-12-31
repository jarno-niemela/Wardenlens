//! Round-2 adversarial tests of the session routes (#292, ADR 0009) through the public
//! `router_with_sessions`, at the real Argon2id cost: unverifiable stored hashes, idle and
//! absolute expiry over many ticks, refused requests never extending a session, the login
//! ignoring credentials, fixation on a failed login, and the throttle charges of section 5.1.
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
    fn disable(&self, name: &str) {
        self.with(|d| {
            for u in &mut d.users {
                if u.name.as_str() == name {
                    u.disabled = true;
                }
            }
        });
    }
    fn sessions(&self) -> usize {
        self.with(|d| d.sessions.len())
    }
    fn flushes(&self) -> usize {
        self.with(|d| d.flushes)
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
}

impl App {
    fn advance(&self, ms: i64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }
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
    App { app, fake, clock }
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
    fn declared(mut self, n: &str) -> Self {
        self.length = Some(n.to_owned());
        self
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

/// `GET /api/v1/session` with the cookie only; status and whether a clearing cookie came back.
async fn bootstrap(a: &App, s: &Session) -> (StatusCode, bool) {
    let resp = send(
        a,
        req(Method::GET, "/api/v1/session").h("cookie", cookie(s)),
    )
    .await;
    let clears = set_cookies(resp.headers())
        .iter()
        .any(|c| c.starts_with(&format!("{COOKIE}=;")) && c.contains("Max-Age=0"));
    (resp.status(), clears)
}

// ---- unverifiable stored hashes (round-1 major) ---------------------------------------------

/// Replaces the salt (field 4) or the hash (field 5) of a PHC string.
fn with_field(phc: &str, index: usize, value: Option<&str>) -> String {
    let mut parts: Vec<String> = phc.split('$').map(str::to_owned).collect();
    match value {
        Some(v) => v.clone_into(&mut parts[index]),
        None => {
            parts.truncate(index);
        }
    }
    parts.join("$")
}

/// Every stored string Argon2 would refuse before hashing must still cost one full verification,
/// with the right password, the same as an unknown user (ADR 0009 section 2.5; equal-work ratio,
/// TEST-8). Round 1 found three of these returning at once.
#[tokio::test]
async fn unverifiable_stored_hashes_cost_one_verification_even_with_the_right_password() {
    let good = current(PW);
    let short_salt = SaltString::encode_b64(&[1u8; 7]).unwrap();
    let rows: Vec<(&str, String)> = vec![
        ("nohash", with_field(&good, 5, None)),
        ("emptyhash", with_field(&good, 5, Some(""))),
        ("shortsalt", with_field(&good, 4, Some(short_salt.as_str()))),
        ("hash31", phc_with(PW, 65_536, 3, 1, 31, &[7u8; 16])),
        ("hash33", phc_with(PW, 65_536, 3, 1, 33, &[7u8; 16])),
        ("hash64", phc_with(PW, 65_536, 3, 1, 64, &[7u8; 16])),
        (
            "badsaltb64",
            with_field(&good, 4, Some("!!!!!!!!!!!!!!!!!!!!!!")),
        ),
        (
            "hashnotb64",
            with_field(
                &good,
                5,
                Some("@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@"),
            ),
        ),
        ("noparams", good.replace("m=65536,t=3,p=1", "")),
        ("badp", good.replace("m=65536,t=3,p=1", "m=8,t=3,p=4")),
        ("zerot", good.replace("t=3", "t=0")),
        ("version16", good.replace("v=19", "v=16")),
        ("argon2d", good.replace("argon2id", "argon2d")),
    ];
    let fake = Fake::default();
    for (i, (name, hash)) in rows.iter().enumerate() {
        fake.add(i64::try_from(i).unwrap() + 10, name, hash, false);
    }
    let a = app_with(fake, SessionLimits::DEFAULT);
    let mut n = 0u32;
    let mut timed = async |user: &str| {
        n += 1;
        // #461: the adaptive extra rounds below can pass 255 calls, so spread over the three
        // documentation ranges (ruled edit); every peer is still distinct.
        let net =
            ["198.51.100", "203.0.113", "192.0.2"][usize::try_from(n / 250).unwrap_or(2).min(2)];
        let r = login(user, PW).peer(format!("{net}.{}:1", n % 250 + 1));
        let t = std::time::Instant::now();
        let resp = a.app.clone().oneshot(r.build()).await.unwrap();
        let el = t.elapsed().as_secs_f64();
        (resp.status(), el)
    };
    // TEST-5(c): minimum of 5 alternating runs, denominator floored at 1 ms.
    let med = |v: Vec<f64>| v.into_iter().fold(f64::INFINITY, f64::min).max(0.001);
    // #292 r4: interleaved baseline (ruled edit)
    // The baseline is sampled alternately with each row, so that load from other tests hits both
    // sides of the comparison alike; each side is reduced to its minimum over 5 paired samples.
    let mut bad = Vec::new();
    for (name, _) in &rows {
        let mut base = Vec::new();
        let mut v = Vec::new();
        // #461: min of at least 7 alternating rounds, order swapped every round (ruled edit).
        // Stress runs saw every baseline sample at 2x (0.309 s vs 0.154 s) while one row sample
        // hit a calm window: under heavy load a calm window is rare, so a fixed-size minimum can
        // miss it on either side. After the 7 mandatory rounds, rounds continue (up to 20 in all)
        // only while the ratio is out of bounds; more samples only lower each minimum, and a
        // row that really does more or less work than the baseline stays out of bounds in
        // every sample. Bounds unchanged.
        for round in 0..20 {
            // #461 r2: same expression as the final assertion (x / base) (ruled edit)
            if round >= 7 && (0.5..2.0).contains(&(med(v.clone()) / med(base.clone()))) {
                break;
            }
            for first_is_base in [round % 2 == 0, round % 2 != 0] {
                if first_is_base {
                    // A fresh unknown name per sample keeps one name under the per-username ceiling.
                    let (st, el) = timed(&format!("nobody{round}x{name}")).await;
                    assert_eq!(st, StatusCode::UNAUTHORIZED);
                    base.push(el);
                } else {
                    let (st, el) = timed(name).await;
                    assert_eq!(st, StatusCode::UNAUTHORIZED, "{name}");
                    v.push(el);
                }
            }
        }
        let (base, x) = (med(base), med(v));
        if !(0.5..2.0).contains(&(x / base)) {
            bad.push(format!("{name}: {x:.3}s vs unknown {base:.3}s"));
        }
    }
    assert!(bad.is_empty(), "unequal work: {bad:?}");
}

// ---- expiry over time -----------------------------------------------------------------------

/// A session used every 5 minutes under a 10-minute idle limit stays alive for the whole absolute
/// lifetime and ends exactly at the absolute limit (no drift from the write-through).
#[tokio::test]
async fn steady_use_keeps_a_session_alive_until_exactly_the_absolute_limit() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    let a = app_with(fake, SessionLimits::new(600, 3600).unwrap());
    let s = log_in(&a).await;
    for tick in 1..12 {
        a.advance(300_000);
        assert_eq!(
            bootstrap(&a, &s).await,
            (StatusCode::OK, false),
            "tick {tick}"
        );
    }
    // T0 + 3300 s; one ms before the absolute limit it is still alive.
    a.advance(299_999);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::OK, false));
    a.advance(1);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::UNAUTHORIZED, false));
}

/// Idle is measured from the last accepted request; `now >= limit` is expired.
#[tokio::test]
async fn idle_expiry_is_exact_to_the_millisecond_and_keeps_the_cookie() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    let a = app_with(fake, SessionLimits::new(600, 3600).unwrap());
    let s = log_in(&a).await;
    a.advance(599_999);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::OK, false));
    a.advance(599_999);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::OK, false));
    a.advance(600_000);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::UNAUTHORIZED, false));
}

/// Requests refused by the Origin, `Sec-Fetch-Site` or CSRF checks never keep a session alive
/// (round-2 claim: `touch` after the checks).
#[tokio::test]
async fn refused_requests_never_extend_a_session() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    let a = app_with(fake, SessionLimits::new(600, 3600).unwrap());
    let s = log_in(&a).await;
    a.advance(500_000);
    let refused = [
        req(Method::GET, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", "https://evil.example"),
        req(Method::GET, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("sec-fetch-site", "cross-site"),
        req(Method::GET, "/api/v1/me/preferences")
            .h("cookie", cookie(&s))
            .h("sec-fetch-site", "same-site"),
        req(Method::PUT, "/api/v1/me/preferences")
            .raw(b"{}")
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", "A".repeat(43)),
        req(Method::PUT, "/api/v1/me/preferences")
            .raw(b"{}")
            .h("cookie", cookie(&s))
            .h("x-wardenlens-csrf", s.csrf.clone()),
        req(Method::DELETE, "/api/v1/session")
            .h("cookie", cookie(&s))
            .h("origin", "null")
            .h("x-wardenlens-csrf", s.csrf.clone()),
    ];
    for r in refused {
        assert_eq!(send(&a, r).await.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(a.fake.flushes(), 0, "a refused request wrote last_seen");
    a.advance(100_000);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::UNAUTHORIZED, false));
}

/// A session whose user is disabled after login ends at the next request on every
/// session route; the cookie stays (ADR 0020 section 2).
#[tokio::test]
async fn disabling_a_user_ends_their_session_on_every_route() {
    let a = app();
    let s = log_in(&a).await;
    a.fake.disable("alice");
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::UNAUTHORIZED, false));
    let r = req(Method::PUT, "/api/v1/me/preferences")
        .raw(br#"{"grid_max":4}"#)
        .h("cookie", cookie(&s))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone());
    assert_eq!(send(&a, r).await.status(), StatusCode::UNAUTHORIZED);
    let r = req(Method::DELETE, "/api/v1/session")
        .h("cookie", cookie(&s))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone());
    assert_eq!(send(&a, r).await.status(), StatusCode::UNAUTHORIZED);
}

/// After logout the old cookie and its CSRF token open nothing.
#[tokio::test]
async fn a_logged_out_cookie_and_its_csrf_token_open_nothing() {
    let a = app();
    let s = log_in(&a).await;
    let out = req(Method::DELETE, "/api/v1/session")
        .h("cookie", cookie(&s))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone());
    assert_eq!(send(&a, out).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(a.fake.sessions(), 0);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::UNAUTHORIZED, false));
    let again = req(Method::DELETE, "/api/v1/session")
        .h("cookie", cookie(&s))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone());
    assert_eq!(send(&a, again).await.status(), StatusCode::UNAUTHORIZED);
    // A new session does not accept the old CSRF token.
    let s2 = log_in(&a).await;
    let r = req(Method::PUT, "/api/v1/me/preferences")
        .raw(b"{}")
        .h("cookie", cookie(&s2))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", s.csrf.clone());
    assert_eq!(send(&a, r).await.status(), StatusCode::FORBIDDEN);
}

// ---- the login ignores credentials; fixation -----------------------------------------------

/// The login is `Public`: a bearer header, a malformed cookie or an ended session never makes it
/// a `401` and never clears anything (ADR 0009 section 3.5).
#[tokio::test]
async fn the_login_ignores_every_credential_and_never_clears_a_cookie() {
    let a = app();
    let ended = log_in(&a).await;
    let out = req(Method::DELETE, "/api/v1/session")
        .h("cookie", cookie(&ended))
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", ended.csrf.clone());
    assert_eq!(send(&a, out).await.status(), StatusCode::NO_CONTENT);
    let cases: Vec<Req> = vec![
        login("alice", PW).h("authorization", "Bearer junk"),
        login("alice", PW).h("authorization", "Basic YWxpY2U6eA=="),
        login("alice", PW).h("cookie", format!("{COOKIE}=not-a-session")),
        login("alice", PW).h("cookie", cookie(&ended)),
    ];
    for (i, r) in cases.into_iter().enumerate() {
        let resp = send(&a, r.peer(format!("203.0.113.{}:1", i + 1))).await;
        assert_eq!(resp.status(), StatusCode::OK, "case {i}");
        let sc = set_cookies(resp.headers());
        assert_eq!(sc.len(), 1, "case {i}: {sc:?}");
        assert!(!sc[0].contains("Max-Age=0"), "case {i}: {sc:?}");
    }
}

/// A failed login must not revoke the presented session: the revoke lives only inside the
/// successful insert (section 3.5).
#[tokio::test]
async fn a_failed_login_leaves_the_presented_session_alone() {
    let a = app();
    let s = log_in(&a).await;
    let resp = send(
        &a,
        login("alice", "wrong-password-123")
            .h("cookie", cookie(&s))
            .peer("203.0.113.50:1"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(resp.headers()), Vec::<String>::new());
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::OK, false));
}

/// Duplicates (cookie tossing) revoke nothing; a single valid cookie is revoked by the login.
#[tokio::test]
async fn a_tossed_duplicate_cookie_revokes_nothing_and_a_single_one_is_revoked() {
    let a = app();
    let s = log_in(&a).await;
    let r = login("alice", PW)
        .h("cookie", cookie(&s))
        .h("cookie", cookie(&s))
        .peer("203.0.113.60:1");
    assert_eq!(send(&a, r).await.status(), StatusCode::OK);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::OK, false));
    assert_eq!(a.fake.sessions(), 2);
    let r = login("alice", PW)
        .h("cookie", format!("theme=dark; {}", cookie(&s)))
        .peer("203.0.113.61:1");
    assert_eq!(send(&a, r).await.status(), StatusCode::OK);
    assert_eq!(bootstrap(&a, &s).await, (StatusCode::UNAUTHORIZED, false));
    assert_eq!(a.fake.sessions(), 2);
}

/// The submitted name is trimmed (#919) and ASCII-lowercased; anything else that is not the name is an unknown user.
#[tokio::test]
async fn name_case_and_edge_space_fold_but_inner_space_and_lookalikes_do_not() {
    let a = app();
    let rows: [(&str, StatusCode); 6] = [
        ("ALICE", StatusCode::OK),
        ("Alice", StatusCode::OK),
        (" alice", StatusCode::OK),
        ("al ice", StatusCode::UNAUTHORIZED),
        ("alice\u{0}", StatusCode::UNAUTHORIZED),
        ("\u{0430}lice", StatusCode::UNAUTHORIZED),
    ];
    for (i, (name, want)) in rows.into_iter().enumerate() {
        let r = login(name, PW).peer(format!("203.0.113.{}:1", 100 + i));
        assert_eq!(send(&a, r).await.status(), want, "{name:?}");
    }
}

// ---- throttle charges (section 5.1) ---------------------------------------------------------

/// Twenty bodies that end without a verification (a 400, a 413 from the read limit) exhaust the
/// peer scope: the next login from that peer, even with the right password, is `429` before its
/// body is read.
#[tokio::test]
async fn unverified_ends_are_charged_and_the_twenty_first_is_429() {
    let a = app();
    let peer = "192.0.2.77:1";
    for i in 0..20 {
        let r = if i % 2 == 0 {
            req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .raw(b"{\"username\":\"alice\"}")
                .peer(peer)
        } else {
            // Declares 100 bytes, sends 5000: the read limit is the second line.
            req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .raw(&vec![b' '; 5000])
                .declared("100")
                .peer(peer)
        };
        let st = send(&a, r).await.status();
        assert!(
            st == StatusCode::BAD_REQUEST || st == StatusCode::PAYLOAD_TOO_LARGE,
            "attempt {i}: {st}"
        );
    }
    let resp = send(&a, login("alice", PW).peer(peer)).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(resp.headers().contains_key("retry-after"));
    assert_eq!(a.fake.sessions(), 0);
}

/// Head refusals (Origin, Content-Type, Content-Length) cost the server nothing and charge
/// nothing: after many of them the right password still logs in.
#[tokio::test]
async fn head_refusals_are_never_charged() {
    let a = app();
    let peer = "192.0.2.78:1";
    for i in 0..30 {
        let r = match i % 4 {
            0 => login("alice", "x").h("origin", "https://evil.example"),
            1 => req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .h("content-type", "text/plain")
                .declared("2")
                .raw(b"{}"),
            2 => req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .raw(b"{}")
                .declared("5000"),
            _ => req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .raw(b"{}")
                .declared("+2"),
        };
        let st = send(&a, r.peer(peer)).await.status();
        assert!(st.is_client_error(), "{i}: {st}");
        assert_ne!(st, StatusCode::TOO_MANY_REQUESTS, "{i}");
    }
    assert_eq!(
        send(&a, login("alice", PW).peer(peer)).await.status(),
        StatusCode::OK
    );
}

/// A store failure is the server's fault: `503`, never a counted failure, whatever the count.
#[tokio::test]
async fn store_failures_are_503_and_never_charged() {
    let a = app();
    let peer = "192.0.2.79:1";
    a.fake.fail_list.store(true, Ordering::SeqCst);
    for i in 0..25 {
        let resp = send(&a, login("alice", PW).peer(peer)).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "list {i}");
        assert_eq!(resp.headers()["retry-after"], "5");
    }
    a.fake.fail_list.store(false, Ordering::SeqCst);
    a.fake.fail_insert.store(true, Ordering::SeqCst);
    for i in 0..6 {
        let resp = send(&a, login("alice", PW).peer(peer)).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "insert {i}");
    }
    a.fake.fail_insert.store(false, Ordering::SeqCst);
    assert_eq!(
        send(&a, login("alice", PW).peer(peer)).await.status(),
        StatusCode::OK
    );
}

/// Five wrong passwords for one (name, peer) pair are the hard limit; the same name from another
/// peer, and another name from the same peer, still log in (the pair is the key).
#[tokio::test]
async fn the_pair_limit_is_per_name_and_peer() {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW), false);
    fake.add(2, "bob", &current(PW), false);
    let a = app_with(fake, SessionLimits::DEFAULT);
    let peer = "192.0.2.80:1";
    for _ in 0..5 {
        let st = send(&a, login("alice", "wrong-password-123").peer(peer))
            .await
            .status();
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        send(&a, login("ALICE", PW).peer(peer)).await.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the name key is case-folded"
    );
    assert_eq!(
        send(&a, login("alice", PW).peer("192.0.2.81:1"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(&a, login("bob", PW).peer(peer)).await.status(),
        StatusCode::OK
    );
}

// ---- preferences numbers --------------------------------------------------------------------

/// Numbers that are not integers in range are `422` whatever their JSON spelling (the
/// documented contract of the `PUT`), and a valid one round-trips.
#[tokio::test]
async fn preference_numbers_of_every_spelling() {
    let a = app();
    let s = log_in(&a).await;
    let put = |body: &'static str| {
        req(Method::PUT, "/api/v1/me/preferences")
            .raw(body.as_bytes())
            .h("cookie", cookie(&s))
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", s.csrf.clone())
    };
    let rows: [(&str, StatusCode); 8] = [
        (r#"{"grid_max":4.0}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":4.5}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":-0}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":4e0}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":null}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":1e400}"#, StatusCode::UNPROCESSABLE_ENTITY),
        ("{}", StatusCode::OK),
        (r#" { "grid_max" : 16 } "#, StatusCode::OK),
    ];
    let mut wrong = Vec::new();
    for (body, want) in rows {
        let got = send(&a, put(body)).await.status();
        if got != want {
            wrong.push(format!("{body}: {got}, expected {want}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
    let resp = send(
        &a,
        req(Method::GET, "/api/v1/me/preferences").h("cookie", cookie(&s)),
    )
    .await;
    let v: Value = serde_json::from_str(&body_of(resp).await).unwrap();
    assert_eq!(v["grid_max"], 16);
}

// ---- hash queue -----------------------------------------------------------------------------

/// A burst of correct logins over the 2 running + 4 waiting hash queue: every answer is a
/// session or an uncharged `503` with `Retry-After: 5`, each `200` has exactly one stored
/// session, and the queue's waiter count does not leak (the next login after the burst works,
/// repeatedly).
#[tokio::test]
async fn a_login_burst_never_leaks_queue_places_or_sessions() {
    let a = app();
    for round in 0..3u32 {
        let mut set = tokio::task::JoinSet::new();
        for i in 0..12u32 {
            let r = login("alice", PW).peer(format!("10.{round}.{i}.1:1"));
            let app = a.app.clone();
            set.spawn(async move { app.oneshot(r.build()).await.unwrap() });
        }
        let mut ok = 0usize;
        while let Some(resp) = set.join_next().await {
            let resp = resp.unwrap();
            match resp.status() {
                StatusCode::OK => ok = ok.saturating_add(1),
                StatusCode::SERVICE_UNAVAILABLE => {
                    assert_eq!(resp.headers()["retry-after"], "5");
                }
                other => panic!("round {round}: {other}"),
            }
        }
        assert!(ok >= 1, "round {round}: no login got through");
        let before = a.fake.sessions();
        let resp = send(&a, login("alice", PW).peer(format!("10.{round}.200.1:1"))).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "round {round}: after the burst"
        );
        assert_eq!(a.fake.sessions(), before.saturating_add(1));
    }
}
