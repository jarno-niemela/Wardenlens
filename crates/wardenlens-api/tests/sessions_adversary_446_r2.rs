//! Adversarial tests of the login admission, round 2 (#446, ADR 0009 sections 5.1 and 5.2),
//! through the public `router_with_sessions`: the bounds of every store step on the login path
//! (the user read, the rehash and the insert, each under `STORE_STEP`, and the job under
//! `JOB_DEADLINE`), the charge never taken for a server-side end (a stall, a panic, a busy key),
//! and one peer key across its renderings. Ordering is by the current-thread scheduler, the paused
//! clock and gated ports, never a sleep; real time is only a hang guard.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use argon2::password_hash::{PasswordHasher as _, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::header::{CONTENT_LENGTH, RETRY_AFTER};
use axum::http::{Method, Request, Response, StatusCode};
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
const PW: &str = "synthetic-pass-446r2";
const LAN: &str = "192.0.2.10:50000";
/// ADR 0009 section 5.2 as restated by #446: one store step's backstop.
const STORE_STEP: Duration = Duration::from_secs(3);
/// The request future's wait for the job after the units are granted.
const JOB_DEADLINE: Duration = Duration::from_secs(10);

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

/// A store whose three login steps can each be wedged (never answer) or made to panic.
#[derive(Clone, Default)]
struct Fake {
    users: Arc<Mutex<Vec<UserRecord>>>,
    sessions: Arc<Mutex<Vec<SessionRecord>>>,
    list_stall: Arc<AtomicBool>,
    list_panic: Arc<AtomicBool>,
    rehash_stall: Arc<AtomicBool>,
    insert_stall: Arc<AtomicBool>,
    lists: Arc<AtomicUsize>,
    rehashes: Arc<AtomicUsize>,
    inserts: Arc<AtomicUsize>,
}

impl Fake {
    fn add(&self, id: i64, name: &str, hash: &str) {
        self.users.lock().unwrap().push(UserRecord {
            id: UserId::new(id).unwrap(),
            name: Username::parse(name).unwrap(),
            role: Role::Viewer,
            password_hash: PasswordHash::new(hash).unwrap(),
            disabled: false,
            created_at: UnixMs::new(T0).unwrap(),
            password_changed_at: UnixMs::new(T0).unwrap(),
            must_change_password: false,
            preferences: UiPreferences::default(),
        });
    }
}

async fn wedge_if(flag: &AtomicBool) {
    if flag.load(Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserStore for Fake {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        assert!(
            !self.list_panic.load(Ordering::SeqCst),
            "the user store panics on purpose"
        );
        wedge_if(&self.list_stall).await;
        Ok(self.users.lock().unwrap().clone())
    }
    async fn find(&self, id: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        Ok(self
            .users
            .lock()
            .unwrap()
            .iter()
            .find(|u| u.id == id)
            .cloned())
    }
    async fn set_preferences(
        &self,
        _: &SessionDigest,
        _: UserId,
        _: &UiPreferences,
        _: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        Ok(ChangeOutcome::NotFound)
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
        _: &Username,
        _: &PasswordHash,
        _: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        self.rehashes.fetch_add(1, Ordering::SeqCst);
        wedge_if(&self.rehash_stall).await;
        Ok(ChangeOutcome::NotFound)
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl SessionStore for Fake {
    async fn find(&self, d: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        Ok(self
            .sessions
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.digest.ct_eq(d))
            .cloned())
    }
    async fn insert_for_login(
        &self,
        login: &LoginInsert,
        _: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        self.inserts.fetch_add(1, Ordering::SeqCst);
        wedge_if(&self.insert_stall).await;
        self.sessions.lock().unwrap().push(login.session.clone());
        Ok(InsertOutcome::Inserted)
    }
    async fn delete(&self, _: &SessionDigest) -> Result<bool, AuthStoreError> {
        Ok(false)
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

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(T0)
    }
}

// ---- harness --------------------------------------------------------------------------------

/// Argon2id of `pw` at `m` KiB, `t` passes (the current cost is 65536 / 3).
fn hashed(pw: &str, m: u32, t: u32) -> String {
    let params = Params::new(m, t, 1, Some(32)).unwrap();
    let salt = SaltString::encode_b64(&[7u8; 16]).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(pw.as_bytes(), &salt)
        .unwrap()
        .to_string()
}

struct App {
    app: Router,
    fake: Fake,
}

/// `stored` is alice's hash.
fn app_with(stored: &str) -> App {
    let fake = Fake::default();
    fake.add(1, "alice", stored);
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
    let clock: Arc<dyn Clock + Send + Sync> = Arc::new(FixedClock);
    let cfg = SessionConfig {
        limits: SessionLimits::DEFAULT,
        allowed_origins: vec![AllowedOrigin::parse_header(ORIGIN_OK).unwrap()],
        secure_origin: true,
        tls: true,
        environment: Environment::Production,
        ui_bundle: None,
        csrf_key: CsrfKey::from_bytes(&[9; 32]),
    };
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
            clock,
            ui: None,
        },
    )
    .unwrap();
    App { app, fake }
}

fn app() -> App {
    app_with(&hashed(PW, 65_536, 3))
}

fn head(peer: &str, declared: usize) -> Request<Body> {
    let mut r = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/session")
        .header("origin", ORIGIN_OK)
        .header("content-type", "application/json")
        .header(CONTENT_LENGTH, declared.to_string())
        .body(Body::empty())
        .unwrap();
    let addr: SocketAddr = peer.parse().unwrap();
    r.extensions_mut().insert(ConnectInfo(addr));
    r
}

fn raw(peer: &str, body: &[u8]) -> Request<Body> {
    let mut r = head(peer, body.len());
    *r.body_mut() = Body::from(body.to_vec());
    r
}

fn login(peer: &str, user: &str, pw: &str) -> Request<Body> {
    let body = serde_json::json!({ "username": user, "password": pw }).to_string();
    raw(peer, body.as_bytes())
}

/// A body that never comes.
struct PendingBody;

impl http_body::Body for PendingBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        std::task::Poll::Pending
    }
}

fn stalled(peer: &str) -> Request<Body> {
    let mut r = head(peer, 50);
    *r.body_mut() = Body::new(PendingBody);
    r
}

fn spawn(a: &App, r: Request<Body>) -> tokio::task::JoinHandle<StatusCode> {
    let app = a.app.clone();
    tokio::spawn(async move { app.oneshot(r).await.unwrap().status() })
}

async fn send(a: &App, r: Request<Body>) -> Response<Body> {
    a.app.clone().oneshot(r).await.unwrap()
}

async fn status(a: &App, r: Request<Body>) -> StatusCode {
    send(a, r).await.status()
}

/// The answer to a request that must come at once (no virtual time spent).
async fn immediate(a: &App, r: Request<Body>) -> StatusCode {
    let start = tokio::time::Instant::now();
    let s = status(a, r).await;
    assert_eq!(start.elapsed(), Duration::ZERO, "answered at once");
    s
}

async fn run_ready() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// Charges `n` unverified failures to `peer` with bad-JSON `400`s (one each).
async fn charge(a: &App, peer: &str, n: usize) {
    for i in 0..n {
        assert_eq!(
            status(a, raw(peer, b"{nope")).await,
            StatusCode::BAD_REQUEST,
            "charge #{i}"
        );
    }
}

/// Whether `peer`'s key is admitted with exactly `left` unverified charges to spare: after
/// `left - 1` more charges a stalled login is still read to its 2 s `408` (admitted), and the one
/// after it is refused `429` at once. Uses up the key.
async fn assert_charges_left(a: &App, peer: &str, left: usize, what: &str) {
    assert!(left >= 1, "{what}: at least the probe itself");
    charge(a, peer, left.saturating_sub(1)).await;
    let start = tokio::time::Instant::now();
    assert_eq!(
        status(a, stalled(peer)).await,
        StatusCode::REQUEST_TIMEOUT,
        "{what}: the last charge before the limit was still admitted"
    );
    assert_eq!(start.elapsed(), Duration::from_secs(2), "{what}");
    assert_eq!(
        immediate(a, stalled(peer)).await,
        StatusCode::TOO_MANY_REQUESTS,
        "{what}: the limit is exactly 20"
    );
}

// ---- the user read is a store step ------------------------------------------------------------

/// A wedged user read is answered at exactly `STORE_STEP` of virtual time, `503` with
/// `Retry-After: 5`, and its key is free the moment the answer is out: the next login from the
/// same key is admitted and logs in at once, and the stall charged nothing.
#[tokio::test(start_paused = true)]
async fn r2_a_wedged_user_read_is_503_at_exactly_the_store_step_and_frees_its_key_at_once() {
    let a = app();
    a.fake.list_stall.store(true, Ordering::SeqCst);
    let start = tokio::time::Instant::now();
    let resp = send(&a, login(LAN, "alice", PW)).await;
    assert_eq!(start.elapsed(), STORE_STEP, "the STORE_STEP bound");
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[RETRY_AFTER], "5");
    a.fake.list_stall.store(false, Ordering::SeqCst);
    let start = tokio::time::Instant::now();
    assert_eq!(status(&a, login(LAN, "alice", PW)).await, StatusCode::OK);
    assert_eq!(start.elapsed(), Duration::ZERO, "the key was already free");
    assert_charges_left(&a, LAN, 20, "a stall is never charged").await;
}

/// ADR 0009 sections 5.1 and 5.2: a server-side failure is never charged. A port that panics in
/// the user read is the server's failure, not the client's; twenty of them from one peer must not
/// lock that peer out. (The real adapter turns a closure panic into `Unavailable`; a port that
/// panics in its own future, before or after the blocking pool, reaches the handler.)
#[tokio::test]
#[ignore = "#465: a port panic before the spawn still charges the peer"]
async fn r2_a_panicking_user_read_is_never_charged_to_the_peer() {
    let a = app();
    a.fake.list_panic.store(true, Ordering::SeqCst);
    for i in 0..20 {
        let t = spawn(&a, login(LAN, "alice", PW));
        assert!(t.await.is_err(), "#{i}: the port's panic reached the task");
    }
    a.fake.list_panic.store(false, Ordering::SeqCst);
    let ok = tokio::time::timeout(Duration::from_secs(60), status(&a, login(LAN, "alice", PW)))
        .await
        .unwrap();
    assert_eq!(
        ok,
        StatusCode::OK,
        "twenty server-side panics locked the honest peer out"
    );
}

// ---- the job's store steps --------------------------------------------------------------------

/// A legacy hash whose rehash **and** insert both wedge: each step is cut at `STORE_STEP`, so the
/// job ends by itself after two of them (6 s of virtual time, under the 10 s `JOB_DEADLINE`, the
/// arithmetic of the `STORE_STEP` docs), with a `503` and `Retry-After: 5`. Meanwhile the key is
/// held by the job (a second login from it is `503` at once); afterwards it is free at once.
/// Six such logins (one more than the pair limit) charge and count nothing: the right password
/// then logs in, and the peer still has all 20 of its charges.
#[tokio::test(start_paused = true)]
async fn r2_wedged_rehash_and_insert_end_the_job_at_two_store_steps_uncounted() {
    let a = app_with(&hashed(PW, 8, 1));
    a.fake.rehash_stall.store(true, Ordering::SeqCst);
    a.fake.insert_stall.store(true, Ordering::SeqCst);
    for i in 0..6 {
        let start = tokio::time::Instant::now();
        let t = {
            let app = a.app.clone();
            let r = login(LAN, "alice", PW);
            tokio::spawn(async move { app.oneshot(r).await.unwrap() })
        };
        // Into the rehash: the key is the job's now.
        let guard = std::time::Instant::now();
        while a.fake.rehashes.load(Ordering::SeqCst) <= i && !t.is_finished() {
            assert!(
                guard.elapsed() < Duration::from_secs(60),
                "hang guard: #{i} never reached the rehash"
            );
            tokio::task::yield_now().await;
        }
        assert!(
            !t.is_finished(),
            "#{i}: answered {:?} before the rehash",
            t.await.unwrap().status()
        );
        assert_eq!(
            immediate(&a, login(LAN, "alice", PW)).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "#{i}: the key is held by the job"
        );
        let resp = t.await.unwrap();
        let took = start.elapsed();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "#{i}");
        assert_eq!(resp.headers()[RETRY_AFTER], "5", "#{i}");
        assert_eq!(took, STORE_STEP * 2, "#{i}: two store steps, by the job");
        assert!(took < JOB_DEADLINE, "#{i}");
        assert_eq!(a.fake.inserts.load(Ordering::SeqCst), i + 1, "#{i}");
    }
    a.fake.rehash_stall.store(false, Ordering::SeqCst);
    a.fake.insert_stall.store(false, Ordering::SeqCst);
    let start = tokio::time::Instant::now();
    let ok = status(&a, login(LAN, "alice", PW)).await;
    assert_eq!(
        (ok, start.elapsed()),
        (StatusCode::OK, Duration::ZERO),
        "six server-side failures were counted or the key was still held"
    );
    assert_charges_left(&a, LAN, 20, "a store stall in the job is never charged").await;
}

// ---- the busy key and the peer key's renderings -------------------------------------------------

/// A login refused because its key already has one in flight is a `503` with `Retry-After: 5`,
/// at once, and charges nothing: 25 of them while a slow body holds the key, then that body's own
/// `408` is the only charge (19 left).
#[tokio::test(start_paused = true)]
async fn r2_key_busy_refusals_are_immediate_and_never_charged() {
    let a = app();
    let holder = spawn(&a, stalled(LAN));
    run_ready().await;
    for i in 0..25 {
        let start = tokio::time::Instant::now();
        let resp = send(&a, login(LAN, "alice", PW)).await;
        assert_eq!(start.elapsed(), Duration::ZERO, "#{i}");
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "#{i}");
        assert_eq!(resp.headers()[RETRY_AFTER], "5", "#{i}");
    }
    assert_eq!(a.fake.lists.load(Ordering::SeqCst), 0, "no store work");
    assert_eq!(holder.await.unwrap(), StatusCode::REQUEST_TIMEOUT);
    assert_charges_left(&a, LAN, 19, "only the 408 charged").await;
}

/// Charges taken through the IPv4-mapped rendering of an address are the IPv4 key's: ten through
/// `::ffff:a.b.c.d`, nine through `a.b.c.d`, and the twentieth through either renders the key
/// refused for both.
#[tokio::test(start_paused = true)]
async fn r2_charges_through_a_mapped_address_count_for_the_plain_ipv4_key() {
    let a = app();
    charge(&a, "[::ffff:192.0.2.10]:1", 10).await;
    charge(&a, "192.0.2.10:2", 9).await;
    assert_eq!(
        status(&a, stalled("[::ffff:192.0.2.10]:3")).await,
        StatusCode::REQUEST_TIMEOUT,
        "the 20th is still admitted"
    );
    assert_eq!(
        immediate(&a, stalled("192.0.2.10:4")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        immediate(&a, stalled("[::ffff:192.0.2.10]:5")).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// No peer address: `503`, and the store is never touched (nothing to admit, throttle or charge).
#[tokio::test(start_paused = true)]
async fn r2_a_login_with_no_peer_never_reaches_the_store_or_the_body() {
    let a = app();
    for i in 0..10 {
        let mut r = stalled(LAN);
        r.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
        let start = tokio::time::Instant::now();
        let resp = send(&a, r).await;
        assert_eq!(
            start.elapsed(),
            Duration::ZERO,
            "#{i}: the body was not read"
        );
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "#{i}");
        assert_eq!(resp.headers()[RETRY_AFTER], "5", "#{i}");
    }
    assert_eq!(a.fake.lists.load(Ordering::SeqCst), 0);
    assert_eq!(status(&a, login(LAN, "alice", PW)).await, StatusCode::OK);
}
