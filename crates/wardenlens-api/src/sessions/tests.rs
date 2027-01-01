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
    InsertOutcome, LoginInsert, SessionDigest, SessionId, SessionLimits, SessionRecord, SessionUse,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, OwnPassword, UserChange, UserChangeError, UserChangeOutcome, UserRef,
};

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
#[expect(
    clippy::struct_excessive_bools,
    reason = "a test fake with one failure switch per store call"
)]
struct Db {
    users: Vec<UserRecord>,
    sessions: Vec<SessionRecord>,
    rehashes: u32,
    fail_insert: bool,
    fail_list: bool,
    lists: u32,
    fail_rehash: bool,
    fail_flush: bool,
    /// The session is deleted while a use of it is on its way to the store (a logout in another
    /// tab, a password change).
    ended_before_flush: bool,
    flushes: u32,
    user_changed: bool,
    /// `SessionStore::find` fails with this (the event socket's re-validation, #490).
    find_session_error: Option<AuthStoreError>,
    /// `UserStore::find` fails with this.
    find_user_error: Option<AuthStoreError>,
    /// `UserStore::list` calls: the share of callers who are not known yet.
    plain_lists: u32,
    /// `SessionStore::find` calls, and `find_authenticated` calls (#490: a re-validation asks
    /// through the authenticated share).
    plain_finds: u32,
    authenticated_finds: u32,
    /// `SessionStore::count_active` fails.
    fail_count: bool,
    /// `UserAdmin::add` and `UserAdmin::change` of an admin fail with this.
    add_error: Option<AddUserError>,
    change_error: Option<UserChangeError>,
    /// When set, both wait for it.
    change_latch: Option<Arc<Notify>>,
}

impl Db {
    /// The admin whose live session `actor` is.
    fn acting_admin(&self, actor: &Actor, now: UnixMs) -> Option<UserId> {
        let Actor::Session(digest) = actor else {
            return None;
        };
        let alive = |s: &&SessionRecord| s.digest.ct_eq(digest) && !s.has_ended(now);
        let id = self.sessions.iter().find(alive)?.user_id;
        let admin = |u: &UserRecord| u.id == id && !u.disabled && u.role == Role::Admin;
        self.users.iter().any(admin).then_some(id)
    }
}

/// A new password as the index stores it.
trait SetPassword {
    fn set_password(&mut self, hash: &PasswordHash, must_change: bool, now: UnixMs);
}

impl SetPassword for UserRecord {
    fn set_password(&mut self, hash: &PasswordHash, must_change: bool, now: UnixMs) {
        self.password_hash = hash.clone();
        self.must_change_password = must_change;
        let next = UnixMs::new(self.password_changed_at.as_i64().saturating_add(1)).unwrap();
        self.password_changed_at = now.max(next);
    }
}

#[derive(Clone, Default)]
struct Fake {
    db: Arc<Mutex<Db>>,
    /// When set, `insert_for_login` waits for it (a stalled store).
    latch: Option<Arc<Notify>>,
    /// When set, `rehash_password` waits for it (a stalled store).
    rehash_latch: Option<Arc<Notify>>,
    /// When set, `UserStore::list` waits for it (a stalled user read, before the spawn).
    list_latch: Option<Arc<Notify>>,
    /// Signalled when a call actually reaches its latch (`insert_for_login` or `rehash_password`).
    reached: Arc<Notify>,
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
                must_change_password: false,
                preferences: UiPreferences::default(),
            });
        });
    }
    fn lookup(&self, d: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        if let Some(e) = self.with(|db| db.find_session_error) {
            return Err(e);
        }
        Ok(self.with(|db| db.sessions.iter().find(|s| s.digest.ct_eq(d)).cloned()))
    }
    async fn wait_for_change_latch(&self) {
        let latch = self.with(|d| d.change_latch.clone());
        if let Some(latch) = latch {
            self.reached.notify_one();
            latch.notified().await;
        }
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
        self.with(|d| d.plain_lists = d.plain_lists.saturating_add(1));
        self.list_authenticated().await
    }
    async fn list_authenticated(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        if let Some(latch) = &self.list_latch {
            self.reached.notify_one();
            latch.notified().await;
        }
        self.with(|d| {
            d.lists = d.lists.saturating_add(1);
            if d.fail_list {
                Err(AuthStoreError::Unavailable)
            } else {
                Ok(d.users.clone())
            }
        })
    }
    async fn find(&self, id: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        if let Some(e) = self.with(|d| d.find_user_error) {
            return Err(e);
        }
        Ok(self.with(|d| d.users.iter().find(|u| u.id == id).cloned()))
    }
    async fn set_preferences(
        &self,
        by: &SessionDigest,
        id: UserId,
        p: &UiPreferences,
        now: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        // The store's own rule: the live session of this user.
        let is_own = |s: &SessionRecord| s.digest.ct_eq(by) && s.user_id == id && !s.has_ended(now);
        if !self.with(|d| d.sessions.iter().any(is_own)) {
            return Ok(ChangeOutcome::NotFound);
        }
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
    async fn add(&self, actor: &Actor, user: &NewUser) -> Result<UserId, AddUserError> {
        self.wait_for_change_latch().await;
        self.with(|d| {
            d.acting_admin(actor, user.now)
                .ok_or(AddUserError::ActorRefused)?;
            if let Some(e) = d.add_error {
                return Err(e);
            }
            if d.users.iter().any(|u| u.name == user.name) {
                return Err(AddUserError::NameTaken);
            }
            let id = UserId::new(i64::try_from(d.users.len().saturating_add(1)).unwrap()).unwrap();
            d.users.push(UserRecord {
                id,
                name: user.name.clone(),
                role: user.role,
                password_hash: user.password_hash.clone(),
                disabled: false,
                created_at: user.now,
                password_changed_at: user.now,
                must_change_password: user.password_origin.must_change(),
                preferences: UiPreferences::default(),
            });
            Ok(id)
        })
    }
    /// Like the index, but for the last admin, which only [`Db::change_error`] refuses.
    async fn change(
        &self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> Result<UserChangeOutcome, UserChangeError> {
        self.wait_for_change_latch().await;
        self.with(|d| {
            let by = d
                .acting_admin(actor, now)
                .ok_or(UserChangeError::ActorRefused)?;
            if let Some(e) = d.change_error {
                return Err(e);
            }
            let at = d.users.iter().position(|u| match user {
                UserRef::Id(id) => u.id == *id,
                UserRef::Name(name) => u.name == *name,
            });
            let Some(at) = at else {
                return Ok(UserChangeOutcome::NotFound);
            };
            let id = d.users[at].id;
            if id == by {
                return Err(UserChangeError::OwnAccount);
            }
            let u = &mut d.users[at];
            let same = match change {
                UserChange::Role(role) => std::mem::replace(&mut u.role, *role) == *role,
                UserChange::Enable => !std::mem::replace(&mut u.disabled, false),
                UserChange::Disable => std::mem::replace(&mut u.disabled, true),
                UserChange::Delete => {
                    d.users.remove(at);
                    false
                }
                UserChange::Password { hash, origin } => {
                    u.set_password(hash, origin.must_change(), now);
                    false
                }
            };
            if same {
                return Ok(UserChangeOutcome::Same);
            }
            if !matches!(change, UserChange::Enable) {
                d.sessions.retain(|s| s.user_id != id);
            }
            Ok(UserChangeOutcome::Changed)
        })
    }
    async fn change_own_password(
        &self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        self.with(|d| {
            if d.fail_insert {
                return Err(AuthStoreError::Busy);
            }
            let id = new.session.user_id;
            let own =
                |s: &SessionRecord| s.digest.ct_eq(session) && s.user_id == id && !s.has_ended(now);
            let alive = d.sessions.iter().any(own);
            let user = d.users.iter_mut().find(|u| {
                u.id == id
                    && !u.disabled
                    && u.password_changed_at == new.expected_password_changed_at
            });
            let (true, Some(u)) = (alive, user) else {
                return Ok(InsertOutcome::UserChanged);
            };
            u.set_password(&new.hash, false, now);
            d.sessions.retain(|s| s.user_id != id);
            d.sessions.push(new.session.clone());
            Ok(InsertOutcome::Inserted)
        })
    }
    /// Like the index: only while the stored hash is `old`; the timestamp and sessions are kept.
    async fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        if let Some(latch) = &self.rehash_latch {
            self.reached.notify_one();
            latch.notified().await;
        }
        if self.with(|d| d.fail_rehash) {
            return Err(AuthStoreError::Busy);
        }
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
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl SessionStore for Fake {
    async fn find(&self, d: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        self.with(|db| db.plain_finds = db.plain_finds.saturating_add(1));
        self.lookup(d)
    }
    async fn find_authenticated(
        &self,
        d: &SessionDigest,
    ) -> Result<Option<SessionRecord>, AuthStoreError> {
        self.with(|db| db.authenticated_finds = db.authenticated_finds.saturating_add(1));
        self.lookup(d)
    }
    async fn insert_for_login(
        &self,
        login: &LoginInsert,
        _: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        if let Some(latch) = &self.latch {
            self.reached.notify_one();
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
    async fn flush_last_seen(&self, seen: &[SessionUse]) -> Result<(), AuthStoreError> {
        self.with(|db| db.flushes = db.flushes.saturating_add(1));
        if self.with(|db| db.fail_flush) {
            return Err(AuthStoreError::Busy);
        }
        self.with(|db| {
            if db.ended_before_flush {
                db.sessions.clear();
            }
            for usage in seen {
                if let Some(s) = db
                    .sessions
                    .iter_mut()
                    .find(|s| s.digest.ct_eq(&usage.digest))
                {
                    s.touch(usage);
                }
            }
        });
        Ok(())
    }
    async fn count_active(&self, now: UnixMs) -> Result<Vec<(UserId, u32)>, AuthStoreError> {
        if self.with(|d| d.fail_count) {
            return Err(AuthStoreError::Busy);
        }
        let mut counts = std::collections::BTreeMap::new();
        self.with(|d| {
            for s in d.sessions.iter().filter(|s| !s.has_ended(now)) {
                let n: &mut u32 = counts.entry(s.user_id).or_default();
                *n = n.saturating_add(1);
            }
        });
        Ok(counts.into_iter().collect())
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

struct Harness {
    app: Router,
    svc: Arc<SessionService<Fake, Fake>>,
    fake: Fake,
    codec: Arc<PasswordCodec>,
    clock: Arc<FakeClock>,
    csrf_key: CsrfKey,
}

/// 12 h and 7 days: the former defaults, now as explicit values.
fn short_limits() -> SessionLimits {
    SessionLimits::new(43_200, 604_800).unwrap()
}

fn config(tls: bool, secure: bool, env: Environment) -> SessionConfig {
    SessionConfig {
        limits: short_limits(),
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
    // The handlers read the caller the one layer authenticated, so the harness wraps the routes
    // in it (no bearer tokens exist here).
    let (routes, auth) = super::routes_parts(svc.clone());
    let (app, _) = routes.split_for_parts();
    let app = crate::auth::layer_for_tests(app, auth);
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

mod admission;
mod adv_919_r1;
mod adversary_446;
mod capabilities_570;
mod confirm_879;
mod early_refusals_919;
mod lasting_877;
mod layer_293;
mod layer_293_adv_r2;
mod live_301;
mod mask_831;
mod revalidate_490;
mod users_879;
mod verdict_841;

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
            must_change_password: false,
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
async fn a_user_store_failure_is_a_503_with_the_reservation_released_and_nothing_counted() {
    let h = harness();
    h.fake.with(|d| d.fail_list = true);
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[RETRY_AFTER], "5");
    assert_eq!(h.svc.throttle().reservations_in_flight(), 0, "released");
    assert_eq!(h.fake.with(|d| d.lists), 1, "the scan was attempted");
    assert_eq!(h.codec.verifications(), 0);
    h.fake.with(|d| d.fail_list = false);
    for i in 0..5 {
        let r = send(&h, login_req("alice", "wrong-password-1")).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{i}: not counted");
    }
}

/// The throttle is consulted before the user scan: a refused attempt costs no store read.
#[tokio::test]
async fn a_throttled_attempt_does_not_scan_the_users() {
    let h = harness();
    for _ in 0..5 {
        send(&h, login_req("alice", "wrong-password-1")).await;
    }
    let before = h.fake.with(|d| d.lists);
    let resp = send(&h, login_req("alice", "wrong-password-1")).await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(h.fake.with(|d| d.lists), before, "no list() for a 429");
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
        start.elapsed() >= Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert!(
        start.elapsed() < Duration::from_millis(3_500),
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
async fn a_rehash_that_fails_at_the_store_is_logged_and_the_login_still_succeeds() {
    let h = harness();
    let old_hash = old_cost_hash();
    h.fake.with(|d| {
        d.users[0].password_hash = old_hash.clone();
        d.fail_rehash = true;
    });
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(h.fake.sessions(), 1);
    assert_eq!(h.fake.with(|d| d.rehashes), 0, "nothing was rewritten");
    assert_eq!(
        h.fake
            .with(|d| d.users[0].password_hash.expose().to_owned()),
        old_hash.expose(),
        "the old hash is unchanged"
    );
    // Not a counted failure: five wrong passwords are still all 401.
    for i in 0..5 {
        let r = send(&h, login_req("alice", "wrong-password-1")).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{i}");
    }
    // The next login retries the rehash.
    h.fake.with(|d| d.fail_rehash = false);
    assert_eq!(
        send(&h, login_req("alice", PW).peer("192.0.2.50:1"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(h.fake.with(|d| d.rehashes), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_rehash_is_abandoned_at_the_store_step_bound_and_the_login_proceeds() {
    let latch = Arc::new(Notify::new());
    let fake = Fake {
        rehash_latch: Some(latch),
        ..Fake::default()
    };
    let h = harness_with(fake.clone(), config(true, true, Environment::Production));
    let old_hash = old_cost_hash();
    fake.add_user(1, "alice", &old_hash, Role::Viewer);
    let start = tokio::time::Instant::now();
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(3), "{took:?}");
    assert!(took < Duration::from_millis(3_500), "{took:?}");
    assert_eq!(
        fake.sessions(),
        1,
        "the insert ran after the abandoned rehash"
    );
    assert_eq!(fake.with(|d| d.rehashes), 0);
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
    assert_eq!(
        h.fake.with(|d| d.rehashes),
        1,
        "the second device updates zero rows"
    );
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
    // Presented twice (cookie tossing): none is revoked. Use the REAL cookie value of the session
    // that is stored now, once as two pairs of one field and once as two fields.
    let current = h.fake.with(|d| d.sessions[0].clone());
    // The stored row only has the digest; log in again to hold a cookie value we know.
    let real = log_in(&h, "alice").await;
    assert_eq!(h.fake.sessions(), 2);
    let twice_in_one_field = format!("{COOKIE_NAME}={0}; {COOKIE_NAME}={0}", real.cookie_value);
    let r = login_req("alice", PW)
        .peer("192.0.2.31:1")
        .h("cookie", twice_in_one_field);
    assert_eq!(send(&h, r).await.status(), StatusCode::OK);
    let real_digest = digest(&SessionId::parse(&real.cookie_value).unwrap());
    let stored = |d: &SessionDigest| {
        h.fake
            .with(|db| db.sessions.iter().any(|s| s.digest.ct_eq(d)))
    };
    assert!(
        stored(&real_digest),
        "one field, two pairs: nothing revoked"
    );
    assert!(
        stored(&current.digest),
        "the other session is untouched too"
    );
    assert_eq!(h.fake.sessions(), 3);
    let r = login_req("alice", PW)
        .peer("192.0.2.32:1")
        .h("cookie", format!("{COOKIE_NAME}={}", real.cookie_value))
        .h("cookie", format!("{COOKIE_NAME}={}", real.cookie_value));
    assert_eq!(send(&h, r).await.status(), StatusCode::OK);
    assert!(stored(&real_digest), "two fields: nothing revoked");
    assert_eq!(h.fake.sessions(), 4);
    // Control: the same cookie presented once IS revoked (the check above is not vacuous).
    let r = login_req("alice", PW)
        .peer("192.0.2.33:1")
        .h("cookie", format!("{COOKIE_NAME}={}", real.cookie_value));
    assert_eq!(send(&h, r).await.status(), StatusCode::OK);
    assert!(!stored(&real_digest), "presented once: revoked");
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
    // The bootstrap renews the cookie (ADR 0020 section 1): the same id, the same attributes.
    assert_eq!(
        set_cookies(&resp),
        vec![format!(
            "{COOKIE_NAME}={}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=604800",
            l.cookie_value
        )]
    );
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
async fn an_ended_session_is_a_401_that_keeps_the_cookie() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let get = |l: &Login| with_session(req(Method::GET, "/api/v1/session"), l);
    // The idle limit: now >= last_seen + idle is expired at the exact millisecond.
    h.clock.0.store(T0 + 43_200_000 - 1, Ordering::SeqCst);
    assert_eq!(send(&h, get(&l)).await.status(), StatusCode::OK);
    h.clock.0.store(T0 + 43_200_000 * 2, Ordering::SeqCst);
    let resp = send(&h, get(&l)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
    // An unknown (revoked) session is the same.
    let ghost = Login {
        cookie_value: SessionId::from_bytes([1; 32]).expose_cookie_value(),
        csrf: String::new(),
    };
    let resp = send(&h, get(&ghost)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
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
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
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
        (
            "two Sec-Fetch-Site headers",
            unsafe_headers(del(), &l)
                .h("sec-fetch-site", "same-origin")
                .h("sec-fetch-site", "same-origin"),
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
        table: crate::access::ROUTES,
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
        table: crate::access::ROUTES,
    });
    for path in ["/session", "/me/preferences", "/apix/v1/session"] {
        let mut r = req(Method::GET, path).build();
        r.extensions_mut()
            .insert(ConnectInfo("192.0.2.10:1".parse::<SocketAddr>().unwrap()));
        let resp = app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

/// The read-limit 413 is charged to the peer (ADR 0009 section 5.1): one lying-length 413, then 19
/// charged 400s, then the 21st request is the admission peek's 429. Kills a missing charge on the
/// 413 path and a double charge.
#[tokio::test]
async fn a_413_from_the_read_limit_is_charged_to_the_peer_exactly_once() {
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
    assert_eq!(send(&h, r).await.status(), StatusCode::PAYLOAD_TOO_LARGE);
    for i in 0..19 {
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .json(r#"{"x":1}"#);
        assert_eq!(send(&h, r).await.status(), StatusCode::BAD_REQUEST, "{i}");
    }
    assert_eq!(
        send(&h, login_req("alice", PW)).await.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "1 + 19 = 20 charges: the 21st is refused at admission"
    );
}

// ---- GET checks, touch ordering, flush errors -------------------------------------------------

#[tokio::test]
async fn cookie_gets_check_origin_and_fetch_site_when_present_and_need_neither() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    for uri in ["/api/v1/session", "/api/v1/me/preferences"] {
        let get = || with_session(req(Method::GET, uri), &l);
        assert_eq!(
            send(&h, get()).await.status(),
            StatusCode::OK,
            "{uri}: no headers"
        );
        for (k, v, want) in [
            ("origin", ORIGIN_OK, StatusCode::OK),
            ("origin", "HTTPS://NVR.example:443", StatusCode::OK),
            ("sec-fetch-site", "same-origin", StatusCode::OK),
            ("sec-fetch-site", "none", StatusCode::OK),
            ("origin", "https://evil.example", StatusCode::FORBIDDEN),
            ("origin", "null", StatusCode::FORBIDDEN),
            ("sec-fetch-site", "same-site", StatusCode::FORBIDDEN),
            ("sec-fetch-site", "cross-site", StatusCode::FORBIDDEN),
        ] {
            let resp = send(&h, get().h(k, v)).await;
            assert_eq!(resp.status(), want, "{uri} {k}: {v}");
        }
        let two = get().h("origin", ORIGIN_OK).h("origin", ORIGIN_OK);
        assert_eq!(
            send(&h, two).await.status(),
            StatusCode::FORBIDDEN,
            "{uri}: two Origins"
        );
        let two = get()
            .h("sec-fetch-site", "none")
            .h("sec-fetch-site", "none");
        assert_eq!(
            send(&h, two).await.status(),
            StatusCode::FORBIDDEN,
            "{uri}: two Sec-Fetch-Site"
        );
    }
}

fn last_seen(h: &Harness) -> i64 {
    h.fake.with(|d| d.sessions[0].last_seen.as_i64())
}

#[tokio::test]
async fn last_seen_moves_only_after_the_request_passed_its_checks() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    assert_eq!(last_seen(&h), T0);
    h.clock.0.store(T0 + 120_000, Ordering::SeqCst);
    // Refused requests do not keep the session alive.
    let bad_csrf = with_session(req(Method::DELETE, "/api/v1/session"), &l).h("origin", ORIGIN_OK);
    assert_eq!(send(&h, bad_csrf).await.status(), StatusCode::FORBIDDEN);
    let bad_put = with_session(req(Method::PUT, "/api/v1/me/preferences"), &l)
        .h("origin", ORIGIN_OK)
        .json("{}");
    assert_eq!(send(&h, bad_put).await.status(), StatusCode::FORBIDDEN);
    let bad_get = with_session(req(Method::GET, "/api/v1/session"), &l).h("origin", "null");
    assert_eq!(send(&h, bad_get).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(last_seen(&h), T0, "no refused request touched last_seen");
    // A good one does.
    let ok = with_session(req(Method::GET, "/api/v1/session"), &l);
    assert_eq!(send(&h, ok).await.status(), StatusCode::OK);
    assert_eq!(last_seen(&h), T0 + 120_000);
}

#[tokio::test]
async fn a_failed_last_seen_write_is_a_logged_warning_with_the_cause_and_not_an_error() {
    crate::tests::capture();
    let h = harness();
    let l = log_in(&h, "alice").await;
    h.fake.with(|d| d.fail_flush = true);
    h.clock.0.store(T0 + 120_000, Ordering::SeqCst);
    let resp = send(&h, with_session(req(Method::GET, "/api/v1/session"), &l)).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a lost write only makes expiry earlier"
    );
    let out = crate::tests::captured();
    let line = out
        .lines()
        .find(|l| l.contains("could not write last_seen through"))
        .unwrap_or_else(|| panic!("no warning: {out}"));
    assert!(
        line.contains("auth store busy"),
        "the cause is named: {line}"
    );
}

// ---- preferences: types and headers -----------------------------------------------------------

#[tokio::test]
async fn preferences_numbers_that_are_not_i64_and_null_are_422_and_other_types_400() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let put =
        |body: &str| unsafe_headers(req(Method::PUT, "/api/v1/me/preferences"), &l).json(body);
    for (body, want) in [
        (
            r#"{"grid_max":9223372036854775807}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            r#"{"grid_max":9223372036854775808}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            r#"{"grid_max":18446744073709551616}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            r#"{"grid_max":-9223372036854775809}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (r#"{"grid_max":1e300}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":1e400}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":-1e400}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":4.0}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":4e0}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":-0}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":4.5}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#"{"grid_max":null}"#, StatusCode::UNPROCESSABLE_ENTITY),
        (
            r#"{"recap_speed":null,"grid_max":4}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (r#"{"grid_max":"4"}"#, StatusCode::BAD_REQUEST),
        (r#"{"grid_max":true}"#, StatusCode::BAD_REQUEST),
        (r#"{"grid_max":[4]}"#, StatusCode::BAD_REQUEST),
        (r#"{"grid_max":{"a":1}}"#, StatusCode::BAD_REQUEST),
        (r#"{"grid_max":4}"#, StatusCode::OK),
    ] {
        assert_eq!(send(&h, put(body)).await.status(), want, "{body}");
    }
}

#[tokio::test]
async fn preferences_need_exactly_one_json_content_type() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let base = || unsafe_headers(req(Method::PUT, "/api/v1/me/preferences"), &l);
    let mut two = base().json("{}");
    two.headers
        .push(("content-type", "application/json".to_owned()));
    assert_eq!(
        send(&h, two).await.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let mut mixed = base().json("{}");
    mixed
        .headers
        .push(("content-type", "text/plain".to_owned()));
    assert_eq!(
        send(&h, mixed).await.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(send(&h, base().json("{}")).await.status(), StatusCode::OK);
}

// ---- the 10 s backstop starts after the hash units are granted --------------------------------

#[test]
fn the_backstop_does_not_include_the_wait_for_hash_units() {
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
        let held = h.svc.units.clone().try_acquire_many_owned(2).unwrap();
        let app = h.app.clone();
        let r = login_req("alice", PW).build();
        let request = tokio::spawn(async move { app.oneshot(r).await.unwrap() });
        // The login waits 1.5 s for units, gets them, then its job starves on the blocking pool.
        for _ in 0..15 {
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        drop(held);
        // Counted from the grant at 1.5 s, the answer is due at 11.5 s, not at 10 s.
        for _ in 0..95 {
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        tokio::task::yield_now().await;
        assert!(
            !request.is_finished(),
            "10.9 s after the request, 9.4 s after the grant"
        );
        for _ in 0..15 {
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        let resp = request.await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        release.send(()).unwrap();
        blocker.await.unwrap();
    });
}

#[test]
fn setup_errors_name_their_cause() {
    assert_ne!(
        super::SessionSetupError::Random.to_string(),
        super::SessionSetupError::Hasher.to_string()
    );
    assert!(
        super::SessionSetupError::Random
            .to_string()
            .contains("random")
    );
    assert!(
        super::SessionSetupError::Hasher
            .to_string()
            .contains("hasher")
    );
}

/// The CSRF token and every credential header stay out of the trace output of the whole stack.
#[tokio::test]
async fn the_csrf_header_is_redacted_in_trace_output_through_the_full_stack() {
    crate::tests::capture();
    let h = harness();
    let l = log_in(&h, "alice").await;
    let app = crate::tests::router_with_extra(crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: Some(super::routes_shared(h.svc.clone())),
        table: crate::access::ROUTES,
    });
    let mut r = unsafe_headers(req(Method::DELETE, "/api/v1/session"), &l)
        .h("x-control", "visible-marker-292")
        .build();
    r.extensions_mut()
        .insert(ConnectInfo("192.0.2.10:1".parse::<SocketAddr>().unwrap()));
    let resp = app.oneshot(r).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let out = crate::tests::captured();
    assert!(
        out.contains("visible-marker-292"),
        "headers are traced: {out}"
    );
    assert!(!out.contains(&l.csrf), "the CSRF token leaked");
    assert!(!out.contains(&l.cookie_value), "the session id leaked");
}

// ---- the hash units are free while the job waits on the store ---------------------------------

/// Waits (bounded) until the job has actually reached the latch in the store call, which is
/// after its last hash and after the units went back (the fake signals from inside the call).
/// Polling `verifications()` is not enough: on the rehash path the count is taken before the
/// rehash hash is computed and before the permit is dropped.
async fn until_stalled_in_the_store(h: &Harness) {
    let reached = h.fake.reached.clone();
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the job never reached its store step");
    assert_eq!(h.codec.verifications(), 1);
    assert_eq!(h.svc.throttle().reservations_in_flight(), 1);
}

async fn until_finished(h: &Harness) {
    for _ in 0..1000 {
        if h.svc.throttle().reservations_in_flight() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the job never finished");
}

/// ADR 0009 sections 2.4 and 5.2: the units go back after the job's last hash, before its first
/// store step, so a wedged index never pins them. Stalled in the session insert.
#[tokio::test]
async fn the_hash_units_are_free_while_the_job_waits_in_the_session_insert() {
    let (h, latch) = latched();
    let task = tokio::spawn({
        let app = h.app.clone();
        let r = login_req("alice", PW).build();
        async move { app.oneshot(r).await.unwrap() }
    });
    until_stalled_in_the_store(&h).await;
    assert_eq!(
        h.svc.units.available_permits(),
        super::HASH_UNITS,
        "units held in the insert"
    );
    latch.notify_one();
    let resp = task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    until_finished(&h).await;
    assert_eq!(
        h.fake.sessions(),
        1,
        "the session was inserted after the latch"
    );
    assert_eq!(h.svc.units.available_permits(), super::HASH_UNITS);
}

/// The same, stalled in the rehash step (an old-cost hash).
#[tokio::test]
async fn the_hash_units_are_free_while_the_job_waits_in_the_rehash() {
    let latch = Arc::new(Notify::new());
    let fake = Fake {
        rehash_latch: Some(latch.clone()),
        ..Fake::default()
    };
    let h = harness_with(fake.clone(), config(true, true, Environment::Production));
    fake.add_user(1, "alice", &old_cost_hash(), Role::Viewer);
    let task = tokio::spawn({
        let app = h.app.clone();
        let r = login_req("alice", PW).build();
        async move { app.oneshot(r).await.unwrap() }
    });
    until_stalled_in_the_store(&h).await;
    assert_eq!(
        h.svc.units.available_permits(),
        super::HASH_UNITS,
        "units held in the rehash"
    );
    assert_eq!(fake.sessions(), 0, "still before the insert");
    latch.notify_one();
    let resp = task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    until_finished(&h).await;
    assert_eq!(fake.sessions(), 1);
    assert_eq!(fake.with(|d| d.rehashes), 1);
    assert_eq!(h.svc.units.available_permits(), super::HASH_UNITS);
}

// ---- capacity, write-through boundary, body read errors ---------------------------------------

/// A `Scope::Capacity` refusal is the server's `503`, uncharged: with 1024 reservations in flight
/// the next login is `503` and the peer's charge count does not move.
#[tokio::test]
async fn a_capacity_refusal_is_a_503_and_charges_the_peer_nothing() {
    use wardenlens_core::throttle::{MAX_RESERVATIONS, NameKey, Peer};
    let h = harness();
    let now = h.svc.now();
    let mut held = Vec::new();
    for i in 0..MAX_RESERVATIONS {
        let name = NameKey::from_submitted(&format!("held{i}"));
        let peer = Peer::new(std::net::IpAddr::from([
            10,
            1,
            u8::try_from(i / 250).unwrap(),
            u8::try_from(i % 250).unwrap(),
        ]));
        held.push(h.svc.throttle().try_reserve(now, &name, &peer).unwrap());
    }
    assert_eq!(h.svc.throttle().reservations_in_flight(), MAX_RESERVATIONS);
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[RETRY_AFTER], "5");
    assert_eq!(h.codec.verifications(), 0);
    for r in held {
        h.svc.throttle().release(r, now);
    }
    // 19 charged attempts bring the peer to 19; had the 503 been charged, the 20th request would
    // already be refused at admission.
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

/// The write-through boundary of `last_seen` (60 s): one millisecond short is not written, exactly
/// 60 s is.
#[tokio::test]
async fn last_seen_is_written_through_at_exactly_60_seconds_and_not_a_millisecond_before() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let get = || with_session(req(Method::GET, "/api/v1/session"), &l);
    h.clock.0.store(T0 + 59_999, Ordering::SeqCst);
    assert_eq!(send(&h, get()).await.status(), StatusCode::OK);
    assert_eq!(last_seen(&h), T0, "59.999 s: not written");
    h.clock.0.store(T0 + 60_000, Ordering::SeqCst);
    assert_eq!(send(&h, get()).await.status(), StatusCode::OK);
    assert_eq!(last_seen(&h), T0 + 60_000, "exactly 60 s: written");
}

#[tokio::test]
async fn only_the_length_limit_is_a_413_and_any_other_read_failure_a_400() {
    let over = http_body_util::Limited::new(
        http_body_util::Full::new(axum::body::Bytes::from(vec![0u8; 10])),
        5,
    )
    .collect()
    .await
    .unwrap_err();
    let limit = axum::Error::new(over);
    assert_eq!(super::read_failure(&limit), StatusCode::PAYLOAD_TOO_LARGE);
    let other = axum::Error::new(std::io::Error::other("reset"));
    assert_eq!(super::read_failure(&other), StatusCode::BAD_REQUEST);
}

/// A body whose first frame is a read error (a reset), not a limit.
struct BrokenBody;

impl http_body::Body for BrokenBody {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::task::Poll::Ready(Some(Err(std::io::Error::other("reset"))))
    }
}

#[tokio::test]
async fn a_broken_body_is_a_400_on_both_routes_and_the_login_charges_it() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let mut put = unsafe_headers(req(Method::PUT, "/api/v1/me/preferences"), &l)
        .h("content-type", "application/json")
        .build();
    *put.body_mut() = Body::new(BrokenBody);
    assert_eq!(
        h.app.clone().oneshot(put).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let mut login = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .h("content-length", "40")
        .build();
    *login.body_mut() = Body::new(BrokenBody);
    assert_eq!(
        h.app.clone().oneshot(login).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    // The login's read failure was charged once: 19 more reach 20.
    for i in 0..18 {
        let r = req(Method::POST, "/api/v1/session")
            .h("origin", ORIGIN_OK)
            .json(r#"{"x":1}"#);
        assert_eq!(send(&h, r).await.status(), StatusCode::BAD_REQUEST, "{i}");
    }
    // 1 (broken) + 18 + the login in `log_in` (not charged) = 19; one more is admitted, the next is not.
    let r = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .json(r#"{"x":1}"#);
    assert_eq!(send(&h, r).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        send(&h, login_req("alice", PW)).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[test]
fn a_codec_failure_names_its_cause() {
    use crate::password::PasswordError;
    assert_eq!(
        super::setup_error(PasswordError::Random),
        super::SessionSetupError::Random
    );
    for e in [
        PasswordError::Params,
        PasswordError::Hash,
        PasswordError::Unparsable,
    ] {
        assert_eq!(
            super::setup_error(e),
            super::SessionSetupError::Hasher,
            "{e:?}"
        );
    }
}
