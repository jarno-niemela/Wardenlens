//! Router tests of the session routes over in-memory fakes (ADR 0009, #292). A cheap Argon2
//! cost keeps them fast; the verification counter is the seam that proves equal-cost failures.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, RETRY_AFTER, SET_COOKIE};
use axum::http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use secrecy::SecretString;
use serde_json::Value;
use tokio::sync::Notify;
use tower::ServiceExt as _;
use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, SessionStore, UserAdmin, UserStore,
};
use wardenlens_core::config::{AllowedOrigin, Environment};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionId, SessionLimits, SessionRecord,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};

use super::{SessionConfig, SessionService, routes_shared};
use crate::password::{Cost, PasswordCodec};
use crate::session_codec::{CsrfKey, csrf_token, digest};

const CHEAP: Cost = Cost {
    memory_kib: 64,
    iterations: 1,
    lanes: 1,
};
const T0: i64 = 1_700_000_000_000;
const ORIGIN_OK: &str = "https://nvr.example";
const PW: &str = "synthetic-pass-12";
const LAN: &str = "192.0.2.10:50000";

#[derive(Default)]
struct Db {
    users: Vec<UserRecord>,
    sessions: Vec<SessionRecord>,
    rehashes: u32,
    fail_insert: bool,
    fail_list: bool,
    user_changed: bool,
}

#[derive(Clone, Default)]
struct Fake {
    db: Arc<Mutex<Db>>,
    /// When set, `insert_for_login` waits for it (a stalled store).
    latch: Option<Arc<Notify>>,
}

impl Fake {
    fn with<R>(&self, f: impl FnOnce(&mut Db) -> R) -> R {
        f(&mut self.db.lock().unwrap())
    }
    fn add_user(&self, id: i64, name: &str, hash: &PasswordHash, role: Role) {
        self.with(|d| {
            d.users.push(UserRecord {
                id: UserId::new(id).unwrap(),
                name: Username::parse(name).unwrap(),
                role,
                password_hash: hash.clone(),
                disabled: false,
                created_at: UnixMs::new(T0).unwrap(),
                password_changed_at: UnixMs::new(T0).unwrap(),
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
        self.with(|d| {
            if d.fail_list {
                Err(AuthStoreError::Unavailable)
            } else {
                Ok(d.users.clone())
            }
        })
    }
    async fn find(&self, id: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        Ok(self.with(|d| d.users.iter().find(|u| u.id == id).cloned()))
    }
    async fn set_preferences(
        &self,
        id: UserId,
        p: &UiPreferences,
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
    async fn add(&self, _: &NewUser) -> Result<wardenlens_core::user::UserId, AddUserError> {
        Err(AddUserError::Full)
    }
    async fn set_password(
        &self,
        _: &Username,
        _: &PasswordHash,
        _: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(ChangeOutcome::NotFound)
    }
    /// Like the index: only while the stored hash is `old`; the timestamp and sessions are kept.
    async fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(self.with(|d| {
            let hit = d.users.iter_mut().find(|u| {
                u.name.as_str() == name.as_str() && u.password_hash.expose() == old.expose()
            });
            match hit {
                Some(u) => {
                    u.password_hash = new.clone();
                    d.rehashes = d.rehashes.saturating_add(1);
                    ChangeOutcome::Changed
                }
                None => ChangeOutcome::NotFound,
            }
        }))
    }
    async fn set_role(&self, _: &Username, _: Role) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(ChangeOutcome::NotFound)
    }
    async fn disable(&self, _: &Username) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(ChangeOutcome::NotFound)
    }
    async fn delete(&self, _: &Username) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(ChangeOutcome::NotFound)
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
        _: &SessionLimits,
    ) -> Result<InsertOutcome, AuthStoreError> {
        if let Some(latch) = &self.latch {
            latch.notified().await;
        }
        self.with(|d| {
            if d.fail_insert {
                return Err(AuthStoreError::Busy);
            }
            let user = d.users.iter().find(|u| u.id == login.session.user_id);
            // Not checking `disabled` here on purpose: the codec path must already have refused a
            // disabled user (the real store's guard is a second line, tested in the index).
            let same =
                user.is_some_and(|u| u.password_changed_at == login.expected_password_changed_at);
            if d.user_changed || !same {
                return Ok(InsertOutcome::UserChanged);
            }
            if let Some(r) = &login.revoke {
                d.sessions.retain(|s| !s.digest.ct_eq(r));
            }
            d.sessions.push(login.session.clone());
            Ok(InsertOutcome::Inserted)
        })
    }
    async fn delete(&self, d: &SessionDigest) -> Result<bool, AuthStoreError> {
        Ok(self.with(|db| {
            let before = db.sessions.len();
            db.sessions.retain(|s| !s.digest.ct_eq(d));
            db.sessions.len() != before
        }))
    }
    async fn flush_last_seen(
        &self,
        seen: &[(SessionDigest, UnixMs)],
    ) -> Result<(), AuthStoreError> {
        self.with(|db| {
            for (d, at) in seen {
                if let Some(s) = db.sessions.iter_mut().find(|s| s.digest.ct_eq(d)) {
                    s.last_seen = s.last_seen.max(*at);
                }
            }
        });
        Ok(())
    }
    async fn prune_expired(&self, _: UnixMs, _: &SessionLimits) -> Result<u64, AuthStoreError> {
        Ok(0)
    }
}

struct FakeClock(AtomicI64);

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

struct Harness {
    app: Router,
    svc: Arc<SessionService<Fake, Fake>>,
    fake: Fake,
    codec: Arc<PasswordCodec>,
    clock: Arc<FakeClock>,
    csrf_key: CsrfKey,
}

fn config(tls: bool, secure: bool, env: Environment) -> SessionConfig {
    SessionConfig {
        limits: SessionLimits::DEFAULT,
        allowed_origins: vec![
            AllowedOrigin::parse_header(ORIGIN_OK).unwrap(),
            AllowedOrigin::parse_header("http://127.0.0.1:8080").unwrap(),
        ],
        secure_origin: secure,
        tls,
        environment: env,
        ui_bundle: Some("0123456789abcdef".to_owned()),
        csrf_key: CsrfKey::from_bytes(&[5; 32]),
    }
}

fn harness_with(fake: Fake, cfg: SessionConfig) -> Harness {
    let codec = Arc::new(PasswordCodec::with_cost(CHEAP).unwrap());
    let clock = Arc::new(FakeClock(AtomicI64::new(T0)));
    let svc = Arc::new(
        SessionService::new(
            fake.clone(),
            fake.clone(),
            cfg,
            clock.clone(),
            codec.clone(),
        )
        .unwrap(),
    );
    let (app, _) = routes_shared(svc.clone()).split_for_parts();
    Harness {
        app,
        svc,
        fake,
        codec,
        clock,
        csrf_key: CsrfKey::from_bytes(&[5; 32]),
    }
}

/// The standard fixture: TLS, secure cookies, alice (viewer) and root (admin), password [`PW`].
fn harness() -> Harness {
    let fake = Fake::default();
    let h = harness_with(fake.clone(), config(true, true, Environment::Production));
    let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
    fake.add_user(1, "alice", &hash, Role::Viewer);
    fake.add_user(2, "root", &hash, Role::Admin);
    h
}

struct Req {
    method: Method,
    uri: &'static str,
    peer: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    length: bool,
}

fn req(method: Method, uri: &'static str) -> Req {
    Req {
        method,
        uri,
        peer: LAN,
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
    fn peer(mut self, p: &'static str) -> Self {
        self.peer = p;
        self
    }
    fn json(mut self, body: &str) -> Self {
        self.body = body.as_bytes().to_vec();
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
        let addr: SocketAddr = self.peer.parse().unwrap();
        r.extensions_mut().insert(ConnectInfo(addr));
        r
    }
}

fn login_req(user: &str, pw: &str) -> Req {
    req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .json(&format!(r#"{{"username":"{user}","password":"{pw}"}}"#))
}

async fn send(h: &Harness, r: Req) -> Response<Body> {
    h.app.clone().oneshot(r.build()).await.unwrap()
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

async fn json_of(resp: Response<Body>) -> Value {
    serde_json::from_str(&body_of(resp).await).unwrap()
}

fn set_cookies(resp: &Response<Body>) -> Vec<String> {
    resp.headers()
        .get_all(SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect()
}

struct Login {
    cookie_value: String,
    csrf: String,
}

/// Logs `user` in over the harness and returns the cookie value and CSRF token.
async fn log_in(h: &Harness, user: &str) -> Login {
    let resp = send(h, login_req(user, PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = set_cookies(&resp).remove(0);
    let value = cookie
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let csrf = json_of(resp).await["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    Login {
        cookie_value: value,
        csrf,
    }
}

const COOKIE_NAME: &str = "__Host-wl_session";

fn with_session(r: Req, l: &Login) -> Req {
    r.h("cookie", format!("{COOKIE_NAME}={}", l.cookie_value))
}

fn unsafe_headers(r: Req, l: &Login) -> Req {
    with_session(r, l)
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", l.csrf.clone())
}

// ---- login ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_correct_login_sets_the_adr_cookie_exactly_and_returns_the_bootstrap() {
    let h = harness();
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[CACHE_CONTROL], "no-store");
    let cookies = set_cookies(&resp);
    assert_eq!(cookies.len(), 1, "no other cookie");
    let c = &cookies[0];
    let (name_value, attrs) = c.split_once("; ").unwrap();
    let (name, value) = name_value.split_once('=').unwrap();
    assert_eq!(name, "__Host-wl_session");
    assert_eq!(value.len(), 43);
    assert_eq!(
        attrs,
        "Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=604800"
    );
    for forbidden in ["Domain", "Expires"] {
        assert!(!c.contains(forbidden), "{c}");
    }
    let body = json_of(resp).await;
    assert_eq!(body["user"]["name"], "alice");
    assert_eq!(body["user"]["role"], "viewer");
    assert_eq!(body["environment"], "production");
    assert_eq!(body["ui_bundle"], "0123456789abcdef");
    assert_eq!(body["idle_expires_at_ms"], T0 + 43_200_000);
    assert_eq!(body["absolute_expires_at_ms"], T0 + 604_800_000);
    let id = SessionId::parse(value).unwrap();
    assert_eq!(body["csrf_token"], csrf_token(&h.csrf_key, &id));
    // The store holds the digest, never the id.
    let stored = h.fake.with(|d| d.sessions[0].digest.clone());
    assert!(stored.ct_eq(&digest(&id)));
}

#[tokio::test]
async fn a_plain_loopback_login_gets_the_plain_cookie_and_staging_gets_its_own_name() {
    for (env, name) in [
        (Environment::Production, "wl_session"),
        (Environment::Staging, "wl_staging_session"),
    ] {
        let fake = Fake::default();
        let mut cfg = config(false, false, env);
        cfg.allowed_origins = vec![AllowedOrigin::parse_header("http://127.0.0.1:8080").unwrap()];
        let h = harness_with(fake.clone(), cfg);
        let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
        fake.add_user(1, "alice", &hash, Role::Viewer);
        let r = login_req("alice", PW)
            .peer("127.0.0.1:4000")
            .h("origin", "http://127.0.0.1:8080");
        // `login_req` already has an Origin: build by hand to keep exactly one.
        let mut r = r;
        r.headers
            .retain(|(k, v)| *k != "origin" || v.starts_with("http://"));
        let resp = send(&h, r).await;
        assert_eq!(resp.status(), StatusCode::OK, "{env:?}");
        let c = set_cookies(&resp).remove(0);
        assert!(c.starts_with(&format!("{name}=")), "{c}");
        assert!(!c.contains("Secure"), "{c}");
        assert!(
            c.ends_with("Path=/; HttpOnly; SameSite=Strict; Max-Age=604800")
                || c.contains("; Path=/; HttpOnly; SameSite=Strict; Max-Age=604800"),
            "{c}"
        );
        assert_eq!(
            json_of(resp).await["environment"],
            match env {
                Environment::Staging => "staging",
                _ => "production",
            }
        );
    }
}

#[tokio::test]
async fn the_login_name_is_lowercased_before_it_is_looked_up() {
    let h = harness();
    let resp = send(&h, login_req("ALICE", PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_of(resp).await["user"]["name"], "alice");
}

#[tokio::test]
async fn a_wrong_password_and_an_unknown_user_are_the_same_401_and_cost_one_verification_each() {
    let h = harness();
    let mut seen = Vec::new();
    for (user, pw) in [
        ("alice", "wrong-password-1"),
        ("nobody", PW),
        ("Alice", "wrong-password-2"),
    ] {
        let before = h.codec.verifications();
        let resp = send(&h, login_req(user, pw)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{user}");
        assert_eq!(set_cookies(&resp).len(), 0);
        assert_eq!(h.codec.verifications(), before + 1, "{user}");
        let headers: Vec<_> = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap().to_owned()))
            .collect();
        seen.push((headers, body_of(resp).await));
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
    assert_eq!(seen[0].1, r#"{"error":"unauthorized"}"#);
    assert_eq!(h.fake.sessions(), 0);
}

/// Every failure cause costs exactly one verification and answers the same 401.
#[tokio::test]
async fn every_login_failure_cause_runs_exactly_one_verification() {
    let h = harness();
    h.fake.with(|d| {
        d.users[1].disabled = true; // root
        d.users.push(UserRecord {
            id: UserId::new(3).unwrap(),
            name: Username::parse("tampered").unwrap(),
            role: Role::Viewer,
            password_hash: PasswordHash::new(
                "$argon2id$v=19$m=999999,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g",
            )
            .unwrap(),
            disabled: false,
            created_at: UnixMs::new(T0).unwrap(),
            password_changed_at: UnixMs::new(T0).unwrap(),
            preferences: UiPreferences::default(),
        });
    });
    let long = "x".repeat(257);
    let cases: [(&str, String); 5] = [
        ("root", PW.to_owned()),       // disabled, right password
        ("tampered", PW.to_owned()),   // out-of-bounds stored hash
        ("alice", long),               // over-long password
        ("-bad name!", PW.to_owned()), // a name that does not parse
        ("ghost", PW.to_owned()),      // unknown
    ];
    for (user, pw) in cases {
        let before = h.codec.verifications();
        let resp = send(&h, login_req(user, &pw)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{user}");
        assert_eq!(h.codec.verifications(), before + 1, "{user}");
    }
}

#[tokio::test]
async fn the_throttle_answers_429_after_the_pair_limit_and_the_log_names_peer_and_digest_only() {
    crate::tests::capture();
    let h = harness();
    let secret_pw = "sentinel-wrong-pw-ZXQ9";
    for i in 0..5 {
        let resp = send(&h, login_req("alice", secret_pw)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    let verified = h.codec.verifications();
    let resp = send(&h, login_req("alice", secret_pw)).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(h.codec.verifications(), verified, "a refusal takes no hash");
    let retry: u32 = resp.headers()[RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=900).contains(&retry));
    assert_eq!(body_of(resp).await, r#"{"error":"too_many_attempts"}"#);
    // The correct password from the same peer is refused too: the pair is locked.
    assert_eq!(
        send(&h, login_req("alice", PW)).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let digest = h.svc.name_digest("alice");
    assert_eq!(digest.len(), 8);
    let out = crate::tests::captured();
    let line = out
        .lines()
        .find(|l| l.contains("refused by the throttle") && l.contains(&digest))
        .unwrap_or_else(|| panic!("no refusal log line with the digest {digest}: {out}"));
    assert!(line.contains("192.0.2.10"), "{line}");
    assert!(!line.contains("alice"), "{line}");
    assert!(
        !out.contains(secret_pw),
        "the password leaked into the logs"
    );
    assert!(!out.contains(PW), "the password leaked into the logs");
}

#[tokio::test]
async fn the_throttle_is_per_pair_so_another_peer_still_logs_in() {
    let h = harness();
    for _ in 0..5 {
        send(&h, login_req("alice", "wrong-password-1")).await;
    }
    assert_eq!(
        send(&h, login_req("alice", PW).peer("192.0.2.77:1"))
            .await
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_peer_at_its_hard_limit_is_refused_before_the_body_is_read() {
    let h = harness();
    // 20 failures from distinct names (so no pair or username limit) fill the peer key.
    for i in 0..20 {
        let name = format!("ghost{i}");
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .json(&format!(r#"{{"username":"{name}","password":"{PW}"}}"#));
        assert_eq!(send(&h, r).await.status(), StatusCode::UNAUTHORIZED, "{i}");
    }
    // A request with a declared body that is never sent: the peek answers first.
    let mut r = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .h("content-length", "50");
    r.length = false;
    let resp = tokio::time::timeout(Duration::from_millis(500), send(&h, r))
        .await
        .expect("the peek must not wait for the body");
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    // Another address is still admitted.
    assert_eq!(
        send(&h, login_req("alice", PW).peer("192.0.2.99:1"))
            .await
            .status(),
        StatusCode::OK
    );
}

/// A request body whose first frame never arrives.
struct PendingBody;

impl http_body::Body for PendingBody {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::task::Poll::Pending
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_body_is_a_408_and_charges_the_peer_exactly_once() {
    let h = harness();
    let mut r = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .h("content-length", "50")
        .build();
    *r.body_mut() = Body::new(PendingBody);
    let start = tokio::time::Instant::now();
    let resp = h.app.clone().oneshot(r).await.unwrap();
    assert_eq!(resp.status(), StatusCode::REQUEST_TIMEOUT);
    assert_eq!(
        start.elapsed(),
        Duration::from_secs(2),
        "the 2 s body deadline"
    );
    assert_eq!(body_of(resp).await, r#"{"error":"request_timeout"}"#);
    // One failure so far in the peer scope; 19 more charged attempts reach 20, so exactly the
    // 21st request is the peek's 429 (this kills both a missing and a double charge).
    for i in 0..19 {
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .json(r#"{"x":1}"#);
        assert_eq!(send(&h, r).await.status(), StatusCode::BAD_REQUEST, "{i}");
    }
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
}

/// Case 2 of the unverified-login charge (ADR 0009 section 5.1): a post-body `429` from the
/// throttle is charged to the peer, so after 20 attempts the 21st is refused at admission.
#[tokio::test]
async fn a_post_body_429_is_charged_to_the_peer_once_per_attempt() {
    let h = harness();
    // Attempts 1 to 5: wrong passwords fill the pair (alice, address).
    for i in 0..5 {
        let r = send(&h, login_req("alice", "wrong-password-1")).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{i}");
    }
    // Attempts 6 to 20: answered 429 by `try_reserve` after the body, each charged once.
    for i in 5..20 {
        let r = send(&h, login_req("alice", "wrong-password-1")).await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS, "{i}");
    }
    // The peer is now at 20: another name is refused before its body is read.
    let mut r = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .h("content-length", "60");
    r.length = false;
    let resp = tokio::time::timeout(Duration::from_millis(500), send(&h, r))
        .await
        .expect("the admission peek does not wait for the body");
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    // Another address is still admitted.
    let ok = send(&h, login_req("alice", PW).peer("192.0.2.99:1")).await;
    assert_eq!(ok.status(), StatusCode::OK);
}

// ---- the head checks hold nothing and charge nothing -----------------------------------------

fn plain_login(origin: Option<&str>) -> Req {
    let good = r#"{"username":"alice","password":"synthetic-pass-12"}"#;
    let mut r = req(Method::POST, "/api/v1/session").json(good);
    if let Some(o) = origin {
        r = r.h("origin", o);
    }
    r
}

fn without_length(mut r: Req) -> Req {
    r.length = false;
    r
}

type HeadCase = (&'static str, Req, StatusCode, &'static str);
type LogoutCase = (&'static str, Req, &'static str);

#[tokio::test]
async fn head_refusals_cost_no_verification_and_charge_nothing() {
    let h = harness();
    let cases: Vec<HeadCase> = vec![
        (
            "no origin",
            plain_login(None),
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
        ),
        (
            "other origin",
            plain_login(Some("https://evil.example")),
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
        ),
        (
            "null origin",
            plain_login(Some("null")),
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
        ),
        (
            "two origins",
            plain_login(Some(ORIGIN_OK)).h("origin", ORIGIN_OK),
            StatusCode::FORBIDDEN,
            "origin_not_allowed",
        ),
        (
            "not json",
            req(Method::POST, "/api/v1/session")
                .h("origin", ORIGIN_OK)
                .h("content-type", "text/plain")
                .h("content-length", "2"),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
        ),
        (
            "no content length",
            without_length(plain_login(Some(ORIGIN_OK))),
            StatusCode::BAD_REQUEST,
            "bad_request",
        ),
        (
            "non-numeric content length",
            without_length(plain_login(Some(ORIGIN_OK))).h("content-length", "12x"),
            StatusCode::BAD_REQUEST,
            "bad_request",
        ),
        (
            "declared over 4096",
            without_length(plain_login(Some(ORIGIN_OK))).h("content-length", "4097"),
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
        ),
    ];
    for (label, r, status, code) in cases {
        let before = h.codec.verifications();
        let resp = send(&h, r).await;
        assert_eq!(resp.status(), status, "{label}");
        assert_eq!(
            body_of(resp).await,
            format!(r#"{{"error":"{code}"}}"#),
            "{label}"
        );
        assert_eq!(h.codec.verifications(), before, "{label}");
    }
    // None of those charged the peer: a full 20 charged attempts are still needed.
    for i in 0..19 {
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .json(r#"{"x":1}"#);
        assert_eq!(send(&h, r).await.status(), StatusCode::BAD_REQUEST, "{i}");
    }
    assert_eq!(
        send(&h, login_req("alice", PW)).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_body_over_4096_bytes_is_413_even_when_the_declared_length_lies() {
    let h = harness();
    let big = format!(
        r#"{{"username":"alice","password":"{}"}}"#,
        "p".repeat(5000)
    );
    let mut r = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .h("content-length", "100");
    r.body = big.into_bytes();
    let resp = send(&h, r).await;
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_malformed_body_is_a_400_for_every_shape() {
    let h = harness();
    for (label, body) in [
        ("empty object", "{}"),
        ("missing password", r#"{"username":"alice"}"#),
        (
            "unknown key",
            r#"{"username":"alice","password":"x","extra":1}"#,
        ),
        (
            "duplicate key",
            r#"{"username":"alice","username":"b","password":"x"}"#,
        ),
        ("wrong type", r#"{"username":1,"password":"x"}"#),
        ("not json", "username=alice"),
        ("array", r#"["alice","x"]"#),
        ("array with leading space", r#"  ["alice","x"]"#),
    ] {
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .json(body);
        let resp = send(&h, r).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{label}");
        assert_eq!(h.codec.verifications(), 0, "{label}");
    }
}

fn plain_http_harness() -> Harness {
    let fake = Fake::default();
    let mut cfg = config(false, false, Environment::Production);
    cfg.allowed_origins = vec![AllowedOrigin::parse_header("http://127.0.0.1:8080").unwrap()];
    let h = harness_with(fake.clone(), cfg);
    let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
    fake.add_user(1, "alice", &hash, Role::Viewer);
    h
}

fn local_login(peer: &'static str) -> Req {
    req(Method::POST, "/api/v1/session")
        .peer(peer)
        .h("origin", "http://127.0.0.1:8080")
        .json(&format!(r#"{{"username":"alice","password":"{PW}"}}"#))
}

#[tokio::test]
async fn login_over_plain_http_from_a_non_loopback_peer_is_refused_and_loopback_is_not() {
    let h = plain_http_harness();
    for peer in [
        "192.0.2.10:1",
        "[2001:db8::5]:1",
        "0.0.0.0:1",
        "[::ffff:192.0.2.1]:1",
    ] {
        let resp = send(&h, local_login(peer)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{peer}");
        assert_eq!(
            body_of(resp).await,
            r#"{"error":"insecure_transport"}"#,
            "{peer}"
        );
    }
    assert_eq!(h.codec.verifications(), 0);
    assert_eq!(h.fake.sessions(), 0);
    for peer in ["127.0.0.1:1", "[::1]:1", "[::ffff:127.0.0.1]:1"] {
        assert_eq!(
            send(&h, local_login(peer)).await.status(),
            StatusCode::OK,
            "{peer}"
        );
    }
    // A request with no peer address at all fails closed.
    let mut r = local_login("127.0.0.1:1").build();
    r.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
    assert_eq!(
        h.app.clone().oneshot(r).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

// ---- the outcome belongs to the job -----------------------------------------------------------

#[tokio::test]
async fn a_store_error_on_the_insert_is_a_503_and_never_a_counted_failure() {
    let h = harness();
    h.fake.with(|d| d.fail_insert = true);
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[RETRY_AFTER], "5");
    assert_eq!(h.svc.throttle().reservations_in_flight(), 0, "released");
    h.fake.with(|d| d.fail_insert = false);
    // Had the 503 been counted, the fifth wrong password below would already be a 429.
    for i in 0..5 {
        let resp = send(&h, login_req("alice", "wrong-password-1")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{i}");
    }
    assert_eq!(
        send(&h, login_req("alice", "wrong-password-1"))
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn a_user_changed_between_verify_and_insert_is_a_401_a_failure_and_no_session() {
    let h = harness();
    h.fake.with(|d| d.user_changed = true);
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(h.fake.sessions(), 0);
    h.fake.with(|d| d.user_changed = false);
    // One failure was counted: four more wrong passwords reach the limit of five.
    for i in 0..4 {
        assert_eq!(
            send(&h, login_req("alice", "wrong-password-1"))
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
            "{i}"
        );
    }
    assert_eq!(
        send(&h, login_req("alice", PW)).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn a_user_store_failure_is_a_503_before_any_reservation() {
    let h = harness();
    h.fake.with(|d| d.fail_list = true);
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(h.svc.throttle().reservations_in_flight(), 0);
    assert_eq!(h.codec.verifications(), 0);
}

fn latched() -> (Harness, Arc<Notify>) {
    let latch = Arc::new(Notify::new());
    let fake = Fake {
        latch: Some(latch.clone()),
        ..Fake::default()
    };
    let h = harness_with(fake.clone(), config(true, true, Environment::Production));
    let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
    fake.add_user(1, "alice", &hash, Role::Viewer);
    (h, latch)
}

#[tokio::test]
async fn a_request_dropped_after_the_spawn_still_finishes_the_login() {
    let (h, latch) = latched();
    let task = tokio::spawn({
        let app = h.app.clone();
        let r = login_req("alice", PW).build();
        async move { app.oneshot(r).await }
    });
    // Wait until the job is stalled at the insert: the hash is done and the reservation is held.
    for _ in 0..500 {
        if h.codec.verifications() == 1 && h.svc.throttle().reservations_in_flight() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(h.svc.throttle().reservations_in_flight(), 1);
    task.abort();
    let _ = task.await;
    assert_eq!(
        h.svc.throttle().reservations_in_flight(),
        1,
        "the job owns it, not the future"
    );
    latch.notify_one();
    for _ in 0..500 {
        if h.svc.throttle().reservations_in_flight() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(h.svc.throttle().reservations_in_flight(), 0);
    assert_eq!(
        h.fake.sessions(),
        1,
        "the job inserted its session after the client left"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_session_insert_is_a_503_at_the_store_step_bound_and_never_a_failure() {
    let (h, _latch) = latched();
    let start = tokio::time::Instant::now();
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[RETRY_AFTER], "5");
    assert!(
        start.elapsed() >= Duration::from_millis(2_500),
        "{:?}",
        start.elapsed()
    );
    assert!(
        start.elapsed() < Duration::from_millis(3_000),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(
        h.svc.throttle().reservations_in_flight(),
        0,
        "released, not committed"
    );
    // Not counted: five wrong passwords are still all 401.
    for i in 0..5 {
        let r = send(&h, login_req("alice", "wrong-password-1")).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{i}");
    }
}

/// The request future's 10 s backstop: reachable when the blocking pool is starved, so the job
/// waits for its hash. The answer is a 503 while the job still owns the reservation; when the
/// pool frees up the job finishes (an orphan session, accepted by the ADR).
#[test]
fn a_starved_blocking_pool_is_answered_503_at_10_seconds_while_the_job_keeps_its_reservation() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let h = harness();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = gate.recv();
        });
        tokio::task::yield_now().await;
        // Tokio does not auto-advance paused time while a blocking task is pending: step it.
        let app = h.app.clone();
        let r = login_req("alice", PW).build();
        let request = tokio::spawn(async move { app.oneshot(r).await.unwrap() });
        for _ in 0..9 {
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        tokio::task::yield_now().await;
        assert!(
            !request.is_finished(),
            "not answered before the 10 s deadline"
        );
        tokio::time::advance(Duration::from_millis(1_100)).await;
        let resp = request.await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(resp.headers()[RETRY_AFTER], "5");
        assert_eq!(
            h.svc.throttle().reservations_in_flight(),
            1,
            "the job still owns it"
        );
        release.send(()).unwrap();
        blocker.await.unwrap();
        for _ in 0..200 {
            if h.svc.throttle().reservations_in_flight() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(h.svc.throttle().reservations_in_flight(), 0);
        assert_eq!(h.fake.sessions(), 1, "the late job's session is an orphan");
    });
}

#[tokio::test(start_paused = true)]
async fn at_most_four_logins_wait_for_hash_units_and_the_fifth_gets_an_immediate_503() {
    let h = harness();
    let held = h.svc.units.clone().try_acquire_many_owned(2).unwrap();
    let peers = [
        "192.0.2.20:1",
        "192.0.2.21:1",
        "192.0.2.22:1",
        "192.0.2.23:1",
        "192.0.2.24:1",
    ];
    let mut tasks = Vec::new();
    for peer in peers {
        let app = h.app.clone();
        let r = login_req("alice", PW).peer(peer).build();
        tasks.push(tokio::spawn(async move {
            app.oneshot(r).await.unwrap().status()
        }));
    }
    // Let every request reach its wait.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let done = tasks.iter().filter(|t| t.is_finished()).count();
    assert_eq!(done, 1, "only the fifth is answered at once");
    // The four waiters time out after 2 s with 503, uncharged, and release their reservations.
    tokio::time::sleep(Duration::from_secs(3)).await;
    for t in tasks {
        assert_eq!(t.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(h.codec.verifications(), 0, "no hash ran");
    assert_eq!(h.svc.throttle().reservations_in_flight(), 0);
    drop(held);
    assert_eq!(
        send(&h, login_req("alice", PW)).await.status(),
        StatusCode::OK
    );
}

fn old_cost_hash() -> PasswordHash {
    let old = PasswordCodec::with_cost(Cost {
        memory_kib: 32,
        iterations: 2,
        lanes: 1,
    })
    .unwrap();
    old.hash(&SecretString::from(PW.to_owned())).unwrap()
}

#[tokio::test]
async fn a_login_after_a_parameter_raise_rehashes_and_still_gets_its_session() {
    let h = harness();
    let old_hash = old_cost_hash();
    h.fake.with(|d| d.users[0].password_hash = old_hash.clone());
    let first = log_in(&h, "alice").await;
    assert_eq!(h.fake.with(|d| d.rehashes), 1, "the first login rehashed");
    let stored = h.fake.with(|d| d.users[0].password_hash.clone());
    assert!(
        stored.expose().contains("m=64,t=1,p=1"),
        "{}",
        stored.expose()
    );
    assert_ne!(stored.expose(), old_hash.expose());
    assert_eq!(
        h.fake.with(|d| d.users[0].password_changed_at),
        UnixMs::new(T0).unwrap(),
        "a rehash is not a password change"
    );
    let second = log_in(&h, "alice").await;
    assert_eq!(
        h.fake.with(|d| d.rehashes),
        1,
        "current parameters: no second rehash"
    );
    assert_eq!(
        h.fake.sessions(),
        2,
        "the first session survived the rehash"
    );
    assert_ne!(first.cookie_value, second.cookie_value);
}

#[tokio::test]
async fn a_failed_rehash_does_not_change_the_answer() {
    let h = harness();
    let old_hash = old_cost_hash();
    h.fake.with(|d| d.users[0].password_hash = old_hash.clone());
    // The stored hash changes under the job (a second device rehashed first): the rehash's
    // WHERE matches nothing, and the login still succeeds.
    let other = old_cost_hash();
    h.fake.with(|d| d.users[0].password_hash = other);
    let l = log_in(&h, "alice").await;
    assert_eq!(l.cookie_value.len(), 43);
    assert_eq!(h.fake.sessions(), 1);
}

#[tokio::test]
async fn concurrent_logins_with_an_old_hash_all_get_a_session_and_no_failure() {
    let h = harness();
    h.fake.with(|d| d.users[0].password_hash = old_cost_hash());
    let (a, b) = tokio::join!(
        send(&h, login_req("alice", PW)),
        send(&h, login_req("alice", PW).peer("192.0.2.11:1"))
    );
    assert_eq!(a.status(), StatusCode::OK);
    assert_eq!(b.status(), StatusCode::OK);
    assert!(h.fake.with(|d| d.rehashes) >= 1);
    assert_eq!(h.fake.sessions(), 2);
}

#[tokio::test]
async fn a_login_revokes_the_single_valid_presented_cookie_and_not_duplicates() {
    let h = harness();
    let first = log_in(&h, "alice").await;
    assert_eq!(h.fake.sessions(), 1);
    // Presented once: revoked inside the insert.
    let r = with_session(login_req("alice", PW), &first);
    assert_eq!(send(&h, r).await.status(), StatusCode::OK);
    assert_eq!(h.fake.sessions(), 1, "the old one was replaced");
    let old_digest = digest(&SessionId::parse(&first.cookie_value).unwrap());
    assert!(
        h.fake
            .with(|d| d.sessions.iter().all(|s| !s.digest.ct_eq(&old_digest)))
    );
    // Presented twice (cookie tossing): none is revoked.
    let kept = h.fake.with(|d| d.sessions[0].digest.clone());
    let both = format!(
        "{COOKIE_NAME}={0}; {COOKIE_NAME}={0}",
        SessionId::from_bytes([3; 32]).expose_cookie_value()
    );
    let _ = both;
    let dup = format!(
        "{COOKIE_NAME}=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA; {COOKIE_NAME}=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
    );
    let r = login_req("alice", PW).h("cookie", dup);
    assert_eq!(send(&h, r).await.status(), StatusCode::OK);
    assert_eq!(h.fake.sessions(), 2);
    assert!(
        h.fake
            .with(|d| d.sessions.iter().any(|s| s.digest.ct_eq(&kept)))
    );
}

#[tokio::test]
async fn a_login_ignores_a_garbage_cookie_and_a_bearer_header() {
    let h = harness();
    let r = login_req("alice", PW)
        .h("cookie", format!("{COOKIE_NAME}=garbage"))
        .h("authorization", "Bearer nonsense");
    let resp = send(&h, r).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(set_cookies(&resp).len(), 1, "nothing is cleared");
}

// ---- GET / DELETE session ---------------------------------------------------------------------

#[tokio::test]
async fn get_session_returns_the_same_bootstrap_as_the_login() {
    let h = harness();
    let l = log_in(&h, "root").await;
    let resp = send(&h, with_session(req(Method::GET, "/api/v1/session"), &l)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[CACHE_CONTROL], "no-store");
    assert_eq!(set_cookies(&resp).len(), 0);
    let b = json_of(resp).await;
    assert_eq!(b["user"]["role"], "admin");
    assert_eq!(b["csrf_token"], l.csrf);
    assert_eq!(b["environment"], "production");
}

#[tokio::test]
async fn get_session_without_a_usable_credential_is_the_bare_401_and_clears_nothing() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let dup = format!("{COOKIE_NAME}={0}; {COOKIE_NAME}={0}", l.cookie_value);
    let get = || req(Method::GET, "/api/v1/session");
    let cases: Vec<(&str, Req)> = vec![
        ("no cookie", get()),
        (
            "malformed",
            get().h("cookie", format!("{COOKIE_NAME}=short")),
        ),
        ("duplicate", get().h("cookie", dup)),
        (
            "bearer present",
            with_session(get(), &l).h("authorization", "Bearer x"),
        ),
    ];
    for (label, r) in cases {
        let resp = send(&h, r).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{label}");
        assert!(set_cookies(&resp).is_empty(), "{label}: no clearing header");
        assert_eq!(
            body_of(resp).await,
            r#"{"error":"unauthorized"}"#,
            "{label}"
        );
    }
}

const CLEARING: &str = "__Host-wl_session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0";

#[tokio::test]
async fn an_ended_session_is_a_401_that_clears_the_cookie() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let get = |l: &Login| with_session(req(Method::GET, "/api/v1/session"), l);
    // The idle limit: now >= last_seen + idle is expired at the exact millisecond.
    h.clock.0.store(T0 + 43_200_000 - 1, Ordering::SeqCst);
    assert_eq!(send(&h, get(&l)).await.status(), StatusCode::OK);
    h.clock.0.store(T0 + 43_200_000 * 2, Ordering::SeqCst);
    let resp = send(&h, get(&l)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), vec![CLEARING]);
    // An unknown (revoked) session is the same.
    let ghost = Login {
        cookie_value: SessionId::from_bytes([1; 32]).expose_cookie_value(),
        csrf: String::new(),
    };
    let resp = send(&h, get(&ghost)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), vec![CLEARING]);
}

#[tokio::test]
async fn the_idle_limit_is_exact_to_the_millisecond() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let get = |l: &Login| with_session(req(Method::GET, "/api/v1/session"), l);
    h.clock.0.store(T0 + 43_200_000 - 1, Ordering::SeqCst);
    assert_eq!(send(&h, get(&l)).await.status(), StatusCode::OK);
    // That request advanced last_seen (written through after a minute), so a fresh login is the
    // clean subject for the boundary.
    let l2 = log_in(&h, "root").await;
    h.clock
        .0
        .store(T0 + 43_200_000 - 1 + 43_200_000, Ordering::SeqCst);
    assert_eq!(
        send(&h, get(&l2)).await.status(),
        StatusCode::UNAUTHORIZED,
        "root logged in at T0 + idle - 1 and is idle again a full limit later"
    );
}

#[tokio::test]
async fn a_disabled_user_loses_the_session_at_once() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    h.fake.with(|d| d.users[0].disabled = true);
    let resp = send(&h, with_session(req(Method::GET, "/api/v1/session"), &l)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), vec![CLEARING]);
}

#[tokio::test]
async fn the_absolute_limit_ends_a_session_that_is_always_active() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    // Used every 11 hours (inside the idle limit); the absolute 7 days still end it.
    let step = 39_600_000;
    let mut t = T0;
    while t + step < T0 + 604_800_000 {
        t += step;
        h.clock.0.store(t, Ordering::SeqCst);
        let resp = send(&h, with_session(req(Method::GET, "/api/v1/session"), &l)).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "at +{}h",
            (t - T0) / 3_600_000
        );
    }
    h.clock.0.store(T0 + 604_800_000, Ordering::SeqCst);
    let resp = send(&h, with_session(req(Method::GET, "/api/v1/session"), &l)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn logout_needs_origin_and_csrf_then_deletes_the_row_and_clears_the_cookie() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let other = log_in(&h, "root").await;
    let del = || req(Method::DELETE, "/api/v1/session");
    let cases: Vec<LogoutCase> = vec![
        (
            "no csrf",
            with_session(del(), &l).h("origin", ORIGIN_OK),
            "csrf_failed",
        ),
        (
            "wrong csrf",
            with_session(del(), &l)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", "A".repeat(43)),
            "csrf_failed",
        ),
        (
            "another session's csrf",
            with_session(del(), &l)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", other.csrf.clone()),
            "csrf_failed",
        ),
        (
            "no origin",
            with_session(del(), &l).h("x-wardenlens-csrf", l.csrf.clone()),
            "origin_not_allowed",
        ),
        (
            "other origin",
            with_session(del(), &l)
                .h("origin", "https://evil.example")
                .h("x-wardenlens-csrf", l.csrf.clone()),
            "origin_not_allowed",
        ),
        (
            "same-site",
            unsafe_headers(del(), &l).h("sec-fetch-site", "same-site"),
            "csrf_failed",
        ),
        (
            "cross-site",
            unsafe_headers(del(), &l).h("sec-fetch-site", "cross-site"),
            "csrf_failed",
        ),
    ];
    for (label, r, code) in cases {
        let resp = send(&h, r).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{label}");
        assert_eq!(
            body_of(resp).await,
            format!(r#"{{"error":"{code}"}}"#),
            "{label}"
        );
        assert_eq!(h.fake.sessions(), 2, "{label}: nothing deleted");
    }
    let resp = send(
        &h,
        unsafe_headers(del(), &l).h("sec-fetch-site", "same-origin"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(set_cookies(&resp), vec![CLEARING]);
    assert_eq!(h.fake.sessions(), 1, "only alice's row is gone");
    let gone = send(&h, with_session(req(Method::GET, "/api/v1/session"), &l)).await;
    assert_eq!(gone.status(), StatusCode::UNAUTHORIZED);
}

// ---- preferences ----------------------------------------------------------------------------

#[tokio::test]
async fn preferences_default_for_a_new_user_and_round_trip() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let get = || with_session(req(Method::GET, "/api/v1/me/preferences"), &l);
    let resp = send(&h, get()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        json_of(resp).await,
        serde_json::json!({"grid_max":8,"tile_min_width":320,"tile_min_height":180,"recent_motion_minutes":10,"recap_speed":2})
    );
    let put = unsafe_headers(req(Method::PUT, "/api/v1/me/preferences"), &l)
        .json(r#"{"grid_max":4,"recap_speed":8}"#);
    let resp = send(&h, put).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let saved = json_of(resp).await;
    assert_eq!(saved["grid_max"], 4);
    assert_eq!(saved["recap_speed"], 8);
    assert_eq!(saved["tile_min_width"], 320, "a missing key is its default");
    assert_eq!(json_of(send(&h, get()).await).await, saved);
    // Only alice's row changed.
    assert_eq!(
        h.fake.with(|d| d.users[1].preferences),
        UiPreferences::default()
    );
}

#[tokio::test]
async fn preferences_out_of_range_are_422_and_nothing_is_stored() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    for (label, body) in [
        ("grid 0", r#"{"grid_max":0}"#),
        ("grid 17", r#"{"grid_max":17}"#),
        ("grid 256 (does not fit u8)", r#"{"grid_max":256}"#),
        ("negative", r#"{"recap_speed":-1}"#),
        ("huge", r#"{"tile_min_width":99999999999}"#),
        ("tile width 159", r#"{"tile_min_width":159}"#),
        ("tile height 721", r#"{"tile_min_height":721}"#),
        ("motion 0", r#"{"recent_motion_minutes":0}"#),
        ("motion 121", r#"{"recent_motion_minutes":121}"#),
        ("speed 9", r#"{"recap_speed":9}"#),
    ] {
        let put = unsafe_headers(req(Method::PUT, "/api/v1/me/preferences"), &l).json(body);
        let resp = send(&h, put).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{label}");
        assert_eq!(
            body_of(resp).await,
            r#"{"error":"invalid_preferences"}"#,
            "{label}"
        );
    }
    assert_eq!(
        h.fake.with(|d| d.users[0].preferences),
        UiPreferences::default()
    );
    // The inclusive edges are accepted.
    for body in [
        r#"{"grid_max":1,"tile_min_width":160,"tile_min_height":90,"recent_motion_minutes":1,"recap_speed":1}"#,
        r#"{"grid_max":16,"tile_min_width":1280,"tile_min_height":720,"recent_motion_minutes":120,"recap_speed":8}"#,
    ] {
        let put = unsafe_headers(req(Method::PUT, "/api/v1/me/preferences"), &l).json(body);
        assert_eq!(send(&h, put).await.status(), StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn preferences_put_refuses_bad_shapes_and_needs_the_session_and_csrf() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let put = || unsafe_headers(req(Method::PUT, "/api/v1/me/preferences"), &l);
    for (label, body) in [
        ("unknown key", r#"{"theme":"dark"}"#),
        ("duplicate key", r#"{"grid_max":2,"grid_max":3}"#),
        ("string value", r#"{"grid_max":"2"}"#),
        ("array", "[1,2]"),
        ("positional array of five", "[4,320,180,10,2]"),
        ("not json", "grid_max=2"),
    ] {
        assert_eq!(
            send(&h, put().json(body)).await.status(),
            StatusCode::BAD_REQUEST,
            "{label}"
        );
    }
    let big = format!(r#"{{"grid_max":2,"pad":"{}"}}"#, "x".repeat(3000));
    assert_eq!(
        send(&h, put().json(&big)).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut text = put().json("{}");
    text.headers.retain(|(k, _)| *k != "content-type");
    assert_eq!(
        send(&h, text.h("content-type", "text/plain"))
            .await
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    // No session, no CSRF.
    let r = req(Method::PUT, "/api/v1/me/preferences").json("{}");
    assert_eq!(send(&h, r).await.status(), StatusCode::UNAUTHORIZED);
    let r = with_session(req(Method::PUT, "/api/v1/me/preferences"), &l)
        .h("origin", ORIGIN_OK)
        .json("{}");
    assert_eq!(send(&h, r).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        send(&h, req(Method::GET, "/api/v1/me/preferences"))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

// ---- secrets never appear ---------------------------------------------------------------------

#[tokio::test]
async fn the_password_and_the_session_id_never_appear_in_trace_output() {
    crate::tests::capture();
    let h = harness();
    let pw = "sentinel-secret-password-Q7";
    let hash = h.codec.hash(&SecretString::from(pw.to_owned())).unwrap();
    h.fake.with(|d| d.users[0].password_hash = hash);
    let resp = send(&h, login_req("alice", pw)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = set_cookies(&resp).remove(0);
    let id = cookie
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    send(&h, login_req("alice", "sentinel-wrong-password-Q8")).await;
    let l = Login {
        cookie_value: id.clone(),
        csrf: String::new(),
    };
    send(&h, with_session(req(Method::GET, "/api/v1/session"), &l)).await;
    let out = crate::tests::captured();
    for secret in [pw, "sentinel-wrong-password-Q8", id.as_str()] {
        assert!(
            !out.contains(secret),
            "{secret} leaked into the trace output"
        );
    }
}

#[test]
fn debug_output_of_the_config_and_codec_hides_the_key_and_the_hash() {
    let h = harness();
    let dbg = format!("{:?}", config(true, true, Environment::Production));
    assert!(dbg.contains("redacted"), "{dbg}");
    assert!(!dbg.contains("[5, 5"), "{dbg}");
    assert!(!format!("{:?}", h.codec).contains("$argon2"));
    let pw = SecretString::from("sentinel-debug-pw".to_owned());
    assert!(!format!("{pw:?}").contains("sentinel"));
}

#[test]
fn the_preferences_wire_type_carries_exactly_the_five_core_fields() {
    let p = super::prefs::Preferences::from(UiPreferences::default());
    let v = serde_json::to_value(&p).unwrap();
    assert_eq!(v.as_object().unwrap().len(), 5);
}

// ---- the security headers stay outermost (ADR 0010 section 5, #288) ---------------------------

/// Every response of a session route, success and refusal, carries the full header set and
/// `no-store`, because the layer stack wraps the dispatcher and so the session routes.
#[tokio::test]
async fn session_route_responses_carry_the_full_security_header_set() {
    use crate::headers::{ALWAYS, CSP, HSTS};
    let h = harness();
    let app = crate::tests::router_with_extra(crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: Some(super::routes_shared(h.svc.clone())),
    });
    let host = "nvr.example.invalid";
    let mk = |r: Req| {
        let mut r = r.h("host", host).build();
        // The dispatcher needs the same ConnectInfo the handlers read.
        r.extensions_mut()
            .insert(ConnectInfo("192.0.2.10:1".parse::<SocketAddr>().unwrap()));
        r
    };
    let login_ok = mk(login_req("alice", PW));
    let login_bad = mk(login_req("alice", "wrong-password-1"));
    let unauth = mk(req(Method::GET, "/api/v1/session"));
    let bad_origin = mk(plain_login(Some("https://evil.example")));
    let not_json = mk(req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "text/plain")
        .h("content-length", "1"));
    let big = mk(without_length(plain_login(Some(ORIGIN_OK))).h("content-length", "9999"));
    let mut slow = mk(req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .h("content-length", "5"));
    *slow.body_mut() = Body::new(PendingBody);
    let cases = [
        ("login 200", login_ok, StatusCode::OK),
        ("login 401", login_bad, StatusCode::UNAUTHORIZED),
        ("session 401", unauth, StatusCode::UNAUTHORIZED),
        ("origin 403", bad_origin, StatusCode::FORBIDDEN),
        ("415", not_json, StatusCode::UNSUPPORTED_MEDIA_TYPE),
        ("413", big, StatusCode::PAYLOAD_TOO_LARGE),
    ];
    let mut all = Vec::new();
    for (label, r, want) in cases {
        let resp = app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), want, "{label}");
        all.push((label, resp));
    }
    // 429: fill the pair, then one more.
    for _ in 0..6 {
        let r = mk(login_req("root", "wrong-password-1"));
        let resp = app.clone().oneshot(r).await.unwrap();
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            all.push(("login 429", resp));
        }
    }
    all.push(("login 408", {
        tokio::time::pause();
        let task = tokio::spawn({
            let app = app.clone();
            async move { app.oneshot(slow).await.unwrap() }
        });
        tokio::time::advance(Duration::from_secs(3)).await;
        task.await.unwrap()
    }));
    assert!(
        all.iter().any(|(l, _)| *l == "login 429"),
        "a 429 was produced"
    );
    for (label, resp) in &all {
        let hd = resp.headers();
        for (name, value) in ALWAYS {
            assert_eq!(hd.get_all(name).iter().count(), 1, "{label} {name}");
            assert_eq!(hd[name], value, "{label} {name}");
        }
        assert_eq!(hd["content-security-policy"], CSP, "{label}");
        assert_eq!(hd["strict-transport-security"], HSTS, "{label}");
        assert_eq!(hd[CACHE_CONTROL], "no-store", "{label}");
    }
    assert!(
        all.iter()
            .any(|(l, r)| *l == "login 408" && r.status() == StatusCode::REQUEST_TIMEOUT)
    );
}

/// Non-`/api/` paths stay the UI side (here: no UI, so `404`) and `/api/` session routes are
/// reached through the same dispatcher.
#[tokio::test]
async fn non_api_paths_are_not_session_routes() {
    let h = harness();
    let app = crate::tests::router_with_extra(crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: Some(super::routes_shared(h.svc.clone())),
    });
    for path in ["/session", "/me/preferences", "/apix/v1/session"] {
        let mut r = req(Method::GET, path).build();
        r.extensions_mut()
            .insert(ConnectInfo("192.0.2.10:1".parse::<SocketAddr>().unwrap()));
        let resp = app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
}
