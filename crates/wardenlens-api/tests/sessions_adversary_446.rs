//! Adversarial tests of the login admission (#446, ADR 0009 section 5.1) through the public
//! `router_with_sessions`: the per-key guard across every rendering of one peer key, the bound of
//! the store step that runs inside the slot (the user read), slot and key leaks across a panic
//! and a cancelled request, and the unverified-login charge counted exactly once across every
//! reset point. Ordering is by the current-thread scheduler, the paused clock and a gated port,
//! never a sleep; real time is only a hang guard.
#![expect(clippy::unwrap_used, clippy::panic, reason = "test code")]

mod common;

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use argon2::password_hash::{PasswordHasher as _, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::header::CONTENT_LENGTH;
use axum::http::{Method, Request, StatusCode};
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
const PW: &str = "synthetic-pass-446";
const LAN: &str = "192.0.2.10:50000";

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

/// How the user list behaves.
const LIST_OK: u8 = 0;
/// Never answers (a wedged adapter): the request future must not wait for it forever.
const LIST_STALL: u8 = 1;
/// Panics inside the port.
const LIST_PANIC: u8 = 2;

#[derive(Clone, Default)]
struct Fake {
    users: Arc<Mutex<Vec<UserRecord>>>,
    sessions: Arc<Mutex<Vec<SessionRecord>>>,
    list_mode: Arc<AtomicU8>,
    /// User lists entered (a latch for "the request is inside the user read").
    list_calls: Arc<AtomicUsize>,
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
    fn mode(&self, m: u8) {
        self.list_mode.store(m, Ordering::SeqCst);
    }
    fn lists(&self) -> usize {
        self.list_calls.load(Ordering::SeqCst)
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserStore for Fake {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        match self.list_mode.load(Ordering::SeqCst) {
            LIST_STALL => std::future::pending::<()>().await,
            LIST_PANIC => panic!("the user store panics on purpose"),
            _ => {}
        }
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

fn current(pw: &str) -> String {
    let params = Params::new(65_536, 3, 1, Some(32)).unwrap();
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

fn app() -> App {
    let fake = Fake::default();
    fake.add(1, "alice", &current(PW));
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

/// A body: `head` at once, then after `at` (tokio time) either the end or a reset; or never.
struct ScriptedBody {
    head: Option<Bytes>,
    at: Option<Pin<Box<tokio::time::Sleep>>>,
    reset: bool,
    done: bool,
}

impl http_body::Body for ScriptedBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        if let Some(h) = self.head.take() {
            return Poll::Ready(Some(Ok(http_body::Frame::data(h))));
        }
        if self.done {
            return Poll::Ready(None);
        }
        let Some(at) = self.at.as_mut() else {
            return Poll::Pending;
        };
        if at.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.done = true;
        if self.reset {
            return Poll::Ready(Some(Err(std::io::Error::from(
                std::io::ErrorKind::ConnectionReset,
            ))));
        }
        Poll::Ready(None)
    }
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

/// A login with a complete body of raw bytes (declared length = actual length unless `declared`).
fn raw(peer: &str, body: &[u8], declared: Option<usize>) -> Request<Body> {
    let mut r = head(peer, declared.unwrap_or(body.len()));
    *r.body_mut() = Body::from(body.to_vec());
    r
}

fn login(peer: &str, user: &str, pw: &str) -> Request<Body> {
    let body = serde_json::json!({ "username": user, "password": pw }).to_string();
    raw(peer, body.as_bytes(), None)
}

/// A head whose body never comes.
fn stalled(peer: &str) -> Request<Body> {
    let mut r = head(peer, 50);
    *r.body_mut() = Body::new(ScriptedBody {
        head: None,
        at: None,
        reset: false,
        done: false,
    });
    r
}

/// Ten bytes, then a reset after `at`.
fn reset_mid_body(peer: &str, at: Duration) -> Request<Body> {
    let mut r = head(peer, 50);
    *r.body_mut() = Body::new(ScriptedBody {
        head: Some(Bytes::from_static(b"{\"username")),
        at: Some(Box::pin(tokio::time::sleep(at))),
        reset: true,
        done: false,
    });
    r
}

fn spawn(a: &App, r: Request<Body>) -> tokio::task::JoinHandle<StatusCode> {
    let app = a.app.clone();
    tokio::spawn(async move { app.oneshot(r).await.unwrap().status() })
}

async fn status(a: &App, r: Request<Body>) -> StatusCode {
    a.app.clone().oneshot(r).await.unwrap().status()
}

/// Lets every ready task run (no virtual time passes: nothing here sleeps).
async fn run_ready() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// The answer to a request that must come at once (no virtual time spent).
async fn immediate(a: &App, r: Request<Body>) -> StatusCode {
    let start = tokio::time::Instant::now();
    let s = status(a, r).await;
    assert_eq!(start.elapsed(), Duration::ZERO, "answered at once");
    s
}

// ---- one peer key, every rendering ------------------------------------------------------------

/// The per-key guard holds across the renderings of one key: an IPv4-mapped IPv6 address is its
/// IPv4 address (both directions), and two hosts of one IPv6 /64 are one key; another /64 and
/// another IPv4 address are admitted.
#[tokio::test(start_paused = true)]
async fn one_login_in_flight_across_mapped_ipv4_and_one_ipv6_slash_64() {
    let rows: &[(&str, &str, bool)] = &[
        ("[::ffff:192.0.2.10]:1", "192.0.2.10:2", true),
        ("192.0.2.11:1", "[::ffff:192.0.2.11]:2", true),
        ("[::ffff:c000:20c]:1", "192.0.2.12:2", true),
        (
            "[2001:db8:1:2::1]:1",
            "[2001:db8:1:2:ffff:ffff:ffff:ffff]:2",
            true,
        ),
        ("[2001:db8:1:2::1]:1", "[2001:db8:1:3::1]:2", false),
        ("192.0.2.13:1", "192.0.2.14:2", false),
    ];
    for (first, second, same) in rows {
        let a = app();
        let holder = spawn(&a, stalled(first));
        run_ready().await;
        let other = spawn(&a, stalled(second));
        run_ready().await;
        if *same {
            assert!(other.is_finished(), "{first} then {second}: one key");
            assert_eq!(
                other.await.unwrap(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{first} then {second}"
            );
        } else {
            assert!(!other.is_finished(), "{first} then {second}: two keys");
            assert_eq!(other.await.unwrap(), StatusCode::REQUEST_TIMEOUT);
        }
        assert_eq!(holder.await.unwrap(), StatusCode::REQUEST_TIMEOUT);
    }
}

// ---- the user read is a store step inside the slot ---------------------------------------------

/// A user read that never answers must not hold the slot and the key until the router's 30 s
/// `TimeoutLayer`: the login answers `503` (a server-side failure, ADR 0009 section 5.1 (b))
/// within about the store step's bound (`STORE_STEP`, 2.5 s; 5 s is allowed here). The
/// `STORE_STEP` docs say the API timeout "still bounds a port that does not (a test fake, a future
/// adapter)", but the user read is awaited with no timeout at all.
#[tokio::test(start_paused = true)]
async fn a_wedged_user_read_is_a_503_within_the_store_step_bound() {
    let a = app();
    a.fake.mode(LIST_STALL);
    let start = tokio::time::Instant::now();
    let answer = status(&a, login(LAN, "alice", PW)).await;
    let took = start.elapsed();
    assert_eq!(
        (answer, took <= Duration::from_secs(5)),
        (StatusCode::SERVICE_UNAVAILABLE, true),
        "answered {answer} after {took:?}"
    );
}

/// A server-side stall is never charged to the client (ADR 0009 sections 5.1 and 5.2: "charging
/// them would let a server-side stall ... charge honest users' peer keys"). Twenty logins with the
/// right password whose user read wedges, then the store recovers: the same peer must log in.
/// Observed: each wedged login is cut by the router's `TimeoutLayer` (`408`), which drops the
/// handler future with its `LoginAdmission` still armed, so every one charges the peer, and the
/// honest user is locked out for 15 minutes.
#[tokio::test(start_paused = true)]
async fn twenty_wedged_user_reads_do_not_lock_out_an_honest_peer() {
    let a = app();
    a.fake.mode(LIST_STALL);
    for i in 0..20 {
        let s = status(&a, login(LAN, "alice", PW)).await;
        assert!(
            matches!(
                s,
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::REQUEST_TIMEOUT
            ),
            "#{i}: {s}"
        );
    }
    a.fake.mode(LIST_OK);
    assert_eq!(
        status(&a, login(LAN, "alice", PW)).await,
        StatusCode::OK,
        "the right password after a server stall"
    );
}

/// Eight logins wedged in the user read hold all eight slots; a ninth from another key is `503`
/// at once. Not a defect on its own, but with the unbounded read above it is a permanent login
/// outage: this pins that the ninth still answers (no hang) while the eight are wedged.
#[tokio::test(start_paused = true)]
async fn eight_wedged_user_reads_answer_the_ninth_at_once() {
    let a = app();
    a.fake.mode(LIST_STALL);
    let held: Vec<_> = (20..28)
        .map(|i| spawn(&a, login(&format!("192.0.2.{i}:1"), "alice", PW)))
        .collect();
    run_ready().await;
    assert_eq!(a.fake.lists(), 8, "eight in the user read");
    assert_eq!(
        immediate(&a, login("192.0.2.99:1", "alice", PW)).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    for h in held {
        h.abort();
    }
}

// ---- leaks ------------------------------------------------------------------------------------

/// A port that panics during the user read (twenty times, more than the 8 slots and the hard
/// limit of 20) leaks no slot and no key: the same peer is admitted afterwards and logs in.
#[tokio::test]
async fn a_panicking_user_read_leaks_no_slot_and_no_key() {
    let a = app();
    a.fake.mode(LIST_PANIC);
    for i in 0..9 {
        let t = spawn(&a, login(&format!("192.0.2.{}:1", 30 + i), "alice", PW));
        assert!(t.await.is_err(), "#{i}: the port's panic reached the task");
    }
    let t = spawn(&a, login(LAN, "alice", PW));
    assert!(t.await.is_err());
    a.fake.mode(LIST_OK);
    let ok = tokio::time::timeout(Duration::from_secs(60), status(&a, login(LAN, "alice", PW)))
        .await
        .unwrap();
    assert_eq!(
        ok,
        StatusCode::OK,
        "no slot or key was leaked by the panics"
    );
}

/// A request cancelled while it waits for the user read releases its key at once: the next login
/// from the same key is admitted (and succeeds), not `503`.
#[tokio::test(start_paused = true)]
async fn a_request_cancelled_in_the_user_read_frees_its_key_at_once() {
    let a = app();
    a.fake.mode(LIST_STALL);
    let t = spawn(&a, login(LAN, "alice", PW));
    run_ready().await;
    assert_eq!(a.fake.lists(), 1);
    t.abort();
    assert!(t.await.unwrap_err().is_cancelled());
    a.fake.mode(LIST_OK);
    let ok = tokio::time::timeout(Duration::from_secs(60), status(&a, login(LAN, "alice", PW)))
        .await
        .unwrap();
    assert_eq!(ok, StatusCode::OK);
}

// ---- the charge, exactly once at every reset point ---------------------------------------------

/// One unverified end of each kind, charged once each: a `400` (bad JSON, an unknown key, a
/// non-UTF-8 body, a missing key), a `413` from the read limit, a `408`, a mid-body reset and a
/// reset inside the user read. 19 of them leave the key admitted (a stalled 20th is read until its
/// `408`), and after that 20th the next is a `429` at once. A double charge anywhere makes the 20th
/// a `429`; a missing one makes the 21st a `408`.
#[tokio::test(start_paused = true)]
async fn every_unverified_end_is_charged_exactly_once() {
    type Make = fn() -> Request<Body>;
    let a = app();
    let kinds: [(&str, Make); 7] = [
        ("bad json", || raw(LAN, b"{nope", None)),
        ("unknown key", || {
            raw(LAN, br#"{"username":"a","password":"b","x":1}"#, None)
        }),
        ("not utf-8", || {
            raw(LAN, b"{\"username\":\"\xff\",\"password\":\"b\"}", None)
        }),
        ("missing key", || raw(LAN, br#"{"username":"a"}"#, None)),
        ("over the read limit", || {
            raw(LAN, &[b' '; 5000], Some(4096))
        }),
        ("408", || stalled(LAN)),
        ("mid-body reset", || {
            reset_mid_body(LAN, Duration::from_millis(1_950))
        }),
    ];
    let mut charged = 0;
    let mut round = 0;
    while charged < 19 {
        // A reset inside the user read, every third attempt.
        if round % 3 == 2 {
            a.fake.mode(LIST_STALL);
            let before = a.fake.lists();
            let t = spawn(&a, login(LAN, "alice", "wrong-password-1"));
            run_ready().await;
            assert_eq!(
                a.fake.lists(),
                before + 1,
                "#{charged}: inside the user read"
            );
            t.abort();
            assert!(t.await.unwrap_err().is_cancelled());
            a.fake.mode(LIST_OK);
        } else {
            let (what, make) = &kinds[round % kinds.len()];
            let s = status(&a, make()).await;
            assert!(
                matches!(
                    s,
                    StatusCode::BAD_REQUEST
                        | StatusCode::PAYLOAD_TOO_LARGE
                        | StatusCode::REQUEST_TIMEOUT
                ),
                "#{charged} {what}: {s}"
            );
        }
        charged += 1;
        round += 1;
    }
    // The 20th: still admitted (its body is awaited to the 2 s deadline).
    let start = tokio::time::Instant::now();
    assert_eq!(status(&a, stalled(LAN)).await, StatusCode::REQUEST_TIMEOUT);
    assert_eq!(
        start.elapsed(),
        Duration::from_secs(2),
        "the 20th was admitted"
    );
    // The 21st: refused at admission.
    assert_eq!(
        immediate(&a, stalled(LAN)).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

/// The verified ends and a post-body `429` are counted once each, never twice (the admission is
/// disarmed at the spawn; the pair-scope `429` is charged by the guard alone): five wrong
/// passwords for one name, a sixth refused `429` by the pair scope, then fourteen wrong passwords
/// for unknown names make exactly 20, so the 20th answer is still a `401` and only the next
/// attempt is refused at admission.
#[tokio::test]
async fn verified_failures_and_the_pair_429_are_each_counted_once() {
    let a = app();
    let guard = Duration::from_secs(120);
    let mut n = 0;
    for i in 0..5 {
        let s = tokio::time::timeout(guard, status(&a, login(LAN, "alice", "wrong-password")))
            .await
            .unwrap();
        assert_eq!(s, StatusCode::UNAUTHORIZED, "alice #{i}");
        n += 1;
    }
    let s = tokio::time::timeout(guard, status(&a, login(LAN, "alice", "wrong-password")))
        .await
        .unwrap();
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "the pair scope");
    n += 1;
    for i in 0..14 {
        let s = tokio::time::timeout(
            guard,
            status(&a, login(LAN, &format!("nobody{i}"), "wrong-password")),
        )
        .await
        .unwrap();
        n += 1;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "attempt {n}");
    }
    assert_eq!(n, 20);
    let s = tokio::time::timeout(guard, status(&a, raw(LAN, b"{nope", None)))
        .await
        .unwrap();
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "the 21st is refused");
}
