//! #877 adversary: the public router over a **real index** with a fake clock (ADR 0020 sections 1
//! and 2). A use that meets every way a session ends between its check and its write, the requests
//! that must not renew the cookie, and long use against both limits. Nothing sleeps; synthetic
//! names only.
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "test code: helpers outside #[test] fns, small synthetic times"
)]

use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use hyper::service::Service as _;
use hyper_util::service::TowerToHyperService;
use sha2::{Digest as _, Sha256};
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
    InsertOutcome, LoginInsert, SessionDigest, SessionId, SessionLimits, SessionRecord, SessionUse,
};
use wardenlens_core::storage::{
    OpenedSegment, SegmentCursor, SegmentFiles, SegmentId, SegmentListError, SegmentLister,
    SegmentOpenError, SegmentPage, StorageSnapshot, StorageStatus, StorageStatusError,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::token_store::{NewToken, TokenAdmin, TokenName};
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, LastAdmin, OwnPassword, PasswordOrigin, UserChange, UserChangeError, UserChangeOutcome,
    UserRef,
};
use wardenlens_index::{Index, TokenIndex};

/// The command line with `--force`: these tests are not about the last admin.
const HOST: Actor = Actor::CommandLine(LastAdmin::MayGo);

const T0: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";
const ORIGIN_OK: &str = "https://nvr.example";
const COOKIE: &str = "__Host-wl_session";
const SESSION: &str = "/api/v1/session";
const PREFS: &str = "/api/v1/me/preferences";

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn alice() -> Username {
    Username::parse("alice").unwrap()
}

// ---- ports ----

struct Nothing;

impl CameraDirectory for Nothing {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }
    fn get(
        &self,
        _: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(None))
    }
}

impl CameraStatus for Nothing {
    fn status(&self, _: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(None)
    }
}

impl StorageStatus for Nothing {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(StorageSnapshot::initial()))
    }
}

impl SegmentLister for Nothing {
    fn list(
        &self,
        _: &CameraId,
        _: Timestamp,
        _: Timestamp,
        _: usize,
        _: Option<&SegmentCursor>,
    ) -> impl Future<Output = Result<SegmentPage, SegmentListError>> + Send {
        std::future::ready(Ok(SegmentPage::new(Vec::new(), None)))
    }
}

impl SegmentFiles for Nothing {
    type Handle = std::fs::File;
    fn open_segment(&self, _: SegmentId) -> Result<OpenedSegment<Self::Handle>, SegmentOpenError> {
        Err(SegmentOpenError::NotFound)
    }
}

struct FakeClock(AtomicI64);

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Debug, Clone, Copy)]
enum End {
    Logout,
    Password,
    Role,
    Disable,
    Delete,
    EightLogins,
}

/// The real index; `end` happens once, just before the next write of a use.
#[derive(Clone)]
struct Store {
    index: Arc<TokenIndex>,
    end: Arc<Mutex<Option<End>>>,
}

impl Store {
    async fn apply(&self, end: End) {
        let (ix, name) = (&*self.index, alice());
        let user = UserStore::list(ix).await.unwrap()[0].clone();
        match end {
            End::Logout => assert!(SessionStore::delete(ix, &digest(1)).await.unwrap()),
            End::Password => {
                let hash = PasswordHash::new(HASH).unwrap();
                ix.change(
                    &HOST,
                    &UserRef::Name(name.clone()),
                    &UserChange::Password {
                        hash: hash.clone(),
                        origin: PasswordOrigin::Chosen,
                    },
                    at(T0),
                )
                .await
                .unwrap();
            }
            End::Role => {
                ix.change(
                    &HOST,
                    &UserRef::Name(name.clone()),
                    &UserChange::Role(Role::Admin),
                    at(T0),
                )
                .await
                .unwrap();
            }
            End::Disable => {
                ix.change(
                    &HOST,
                    &UserRef::Name(name.clone()),
                    &UserChange::Disable,
                    at(T0),
                )
                .await
                .unwrap();
            }
            End::Delete => {
                UserAdmin::change(
                    ix,
                    &HOST,
                    &UserRef::Name(name.clone()),
                    &UserChange::Delete,
                    at(T0),
                )
                .await
                .unwrap();
            }
            End::EightLogins => {
                for n in 2..=9 {
                    log_in(ix, user.id, n, T0 + i64::from(n), &SessionLimits::DEFAULT).await;
                }
            }
        }
    }
}

impl UserStore for Store {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        UserStore::list(&*self.index).await
    }
    async fn find(&self, id: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        UserStore::find(&*self.index, id).await
    }
    async fn set_preferences(
        &self,
        session: &SessionDigest,
        id: UserId,
        p: &UiPreferences,
        now: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        self.index.set_preferences(session, id, p, now).await
    }
}

impl UserAdmin for Store {
    async fn add(&self, actor: &Actor, user: &NewUser) -> Result<UserId, AddUserError> {
        self.index.add(actor, user).await
    }
    async fn change(
        &self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> Result<UserChangeOutcome, UserChangeError> {
        self.index.change(actor, user, change, now).await
    }
    async fn change_own_password(
        &self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        self.index.change_own_password(session, new, now).await
    }
    async fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        self.index.rehash_password(name, old, new).await
    }
}

impl SessionStore for Store {
    async fn find(&self, d: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        SessionStore::find(&*self.index, d).await
    }
    async fn insert_for_login(
        &self,
        login: &LoginInsert,
        now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        self.index.insert_for_login(login, now).await
    }
    async fn delete(&self, d: &SessionDigest) -> Result<bool, AuthStoreError> {
        SessionStore::delete(&*self.index, d).await
    }
    async fn flush_last_seen(&self, seen: &[SessionUse]) -> Result<(), AuthStoreError> {
        let end = self.end.lock().unwrap().take();
        if let Some(end) = end {
            self.apply(end).await;
        }
        self.index.flush_last_seen(seen).await
    }
    async fn count_active(&self, now: UnixMs) -> Result<Vec<(UserId, u32)>, AuthStoreError> {
        self.index.count_active(now).await
    }
    async fn prune_expired(&self, now: UnixMs) -> Result<u64, AuthStoreError> {
        self.index.prune_expired(now).await
    }
}

// ---- harness ----

fn id(n: u8) -> SessionId {
    SessionId::from_bytes([n; 32])
}

fn digest(n: u8) -> SessionDigest {
    SessionDigest::from_bytes(Sha256::digest(id(n).as_bytes()).into())
}

fn cookie(n: u8) -> String {
    format!("{COOKIE}={}", id(n).expose_cookie_value())
}

async fn log_in(ix: &TokenIndex, user: UserId, n: u8, now: i64, limits: &SessionLimits) {
    let changed = UserStore::find(ix, user).await.unwrap().unwrap();
    let login = LoginInsert {
        session: SessionRecord::start(digest(n), user, at(now), limits).unwrap(),
        expected_password_changed_at: changed.password_changed_at,
        revoke: None,
    };
    let done = ix.insert_for_login(&login, at(now)).await.unwrap();
    assert_eq!(done, InsertOutcome::Inserted);
}

/// Method, path and headers of a request.
type Attempt<'a> = (Method, &'a str, &'a [(&'a str, &'a str)]);

struct App {
    _dir: tempfile::TempDir,
    service: TowerToHyperService<Router>,
    store: Store,
    clock: Arc<FakeClock>,
    bearer: String,
}

/// The router over a new index with the user alice and her session 1, made at `T0`.
async fn app(limits: SessionLimits) -> App {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let index = Arc::new(TokenIndex::new(
        Index::open(&dir.path().join("index.db")).unwrap(),
    ));
    let user = index
        .add(
            &HOST,
            &NewUser {
                name: alice(),
                role: Role::Viewer,
                password_hash: PasswordHash::new(HASH).unwrap(),
                now: at(T0 - DAY),
                password_origin: PasswordOrigin::Chosen,
            },
        )
        .await
        .unwrap();
    log_in(&index, user, 1, T0, &limits).await;
    let token = Token::generate().unwrap();
    index
        .insert(&NewToken {
            id: *token.id(),
            digest: token.secret().digest(),
            name: TokenName::new("synthetic").unwrap(),
            created_at: at(T0),
            role: Role::Admin,
        })
        .await
        .unwrap();
    let clock = Arc::new(FakeClock(AtomicI64::new(T0)));
    let port: Arc<dyn Clock + Send + Sync> = clock.clone();
    let store = Store {
        index: Arc::clone(&index),
        end: Arc::default(),
    };
    let router = router_with_sessions(
        index,
        Nothing,
        Nothing,
        Nothing,
        Nothing,
        Nothing,
        SessionPorts {
            users: store.clone(),
            sessions: store.clone(),
            config: SessionConfig {
                limits,
                allowed_origins: vec![AllowedOrigin::parse_header(ORIGIN_OK).unwrap()],
                secure_origin: true,
                tls: true,
                environment: Environment::Production,
                ui_bundle: None,
                csrf_key: CsrfKey::from_bytes(&[9; 32]),
            },
            clock: port,
            ui: None,
        },
    )
    .unwrap();
    App {
        _dir: dir,
        service: TowerToHyperService::new(router),
        store,
        clock,
        bearer: format!("Bearer {}", token.expose()),
    }
}

impl App {
    fn set(&self, since_t0: i64) {
        self.clock.0.store(T0 + since_t0, Ordering::SeqCst);
    }

    async fn send(&self, method: Method, path: &str, headers: &[(&str, &str)]) -> Response<Body> {
        let mut req = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        self.service
            .call(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn get(&self, path: &str, n: u8) -> Response<Body> {
        self.send(Method::GET, path, &[("cookie", &cookie(n))])
            .await
    }

    /// `(last_seen, expires_at)` since `T0`.
    async fn times(&self) -> Option<(i64, i64)> {
        SessionStore::find(&*self.store.index, &digest(1))
            .await
            .unwrap()
            .map(|r| (r.last_seen.as_i64() - T0, r.expires_at.as_i64() - T0))
    }
}

fn set_cookies(r: &Response<Body>) -> Vec<String> {
    r.headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect()
}

fn max_age(r: &Response<Body>) -> i64 {
    let all = set_cookies(r);
    assert_eq!(all.len(), 1, "{all:?}");
    let (_, age) = all[0].split_once("Max-Age=").unwrap();
    age.parse().unwrap()
}

// ---- attacks ----

/// Every end of a session lands between the check and the write of a use, on each route that can
/// carry it. The session is gone, and stays gone for every later use.
#[tokio::test]
async fn a_use_that_meets_any_end_of_the_session_leaves_it_ended() {
    for end in [
        End::Logout,
        End::Password,
        End::Role,
        End::Disable,
        End::Delete,
        End::EightLogins,
    ] {
        for path in [SESSION, PREFS] {
            let a = app(SessionLimits::DEFAULT).await;
            a.set(HOUR);
            *a.store.end.lock().unwrap() = Some(end);
            let _ = a.get(path, 1).await;
            assert!(a.store.end.lock().unwrap().is_none(), "the race happened");
            assert_eq!(a.times().await, None, "{end:?} {path}");
            for later in [HOUR, HOUR + MIN, 30 * DAY] {
                a.set(later);
                let r = a.get(SESSION, 1).await;
                assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{end:?} {path}");
                assert!(set_cookies(&r).is_empty(), "{end:?} {path}");
            }
            if matches!(end, End::EightLogins) {
                for n in 2..=9 {
                    assert_eq!(a.get(SESSION, n).await.status(), StatusCode::OK, "{n}");
                }
            }
        }
    }
}

/// A cookie is sent again only for a plain accepted `GET`; a refused request is no use either.
#[tokio::test]
async fn only_an_accepted_get_by_cookie_renews_and_a_refused_one_is_no_use() {
    let a = app(SessionLimits::DEFAULT).await;
    a.set(HOUR);
    let c = cookie(1);
    let twice = format!("{c}; {c}");
    let bearer = a.bearer.as_str();
    let refused: &[Attempt<'_>] = &[
        (
            Method::GET,
            SESSION,
            &[("cookie", &c), ("sec-fetch-site", "cross-site")],
        ),
        (
            Method::GET,
            SESSION,
            &[("cookie", &c), ("sec-fetch-site", "same-site")],
        ),
        (
            Method::GET,
            SESSION,
            &[("cookie", &c), ("origin", "https://evil.example")],
        ),
        (Method::GET, SESSION, &[("cookie", &c), ("origin", "null")]),
        (Method::GET, SESSION, &[("cookie", &twice)]),
        (Method::GET, SESSION, &[("cookie", &c), ("cookie", &c)]),
        (
            Method::GET,
            SESSION,
            &[("cookie", &c), ("authorization", bearer)],
        ),
        (Method::GET, SESSION, &[("authorization", bearer)]),
        (
            Method::GET,
            SESSION,
            &[("cookie", &c), ("authorization", "Bearer x")],
        ),
        (Method::GET, "/api/v1/session/", &[("cookie", &c)]),
        (Method::OPTIONS, SESSION, &[("cookie", &c)]),
        (Method::PUT, SESSION, &[("cookie", &c)]),
        (
            Method::DELETE,
            SESSION,
            &[("cookie", &c), ("origin", ORIGIN_OK)],
        ),
    ];
    for (method, path, headers) in refused {
        let r = a.send(method.clone(), path, headers).await;
        assert!(
            r.status().is_client_error(),
            "{method} {path} {headers:?} {}",
            r.status()
        );
        assert_eq!(
            set_cookies(&r),
            Vec::<String>::new(),
            "{method} {path} {headers:?}"
        );
        assert_eq!(
            a.times().await,
            Some((0, 400 * DAY)),
            "{method} {path} {headers:?}"
        );
    }
    let head = a.send(Method::HEAD, SESSION, &[("cookie", &c)]).await;
    assert_eq!(
        (head.status(), set_cookies(&head).len()),
        (StatusCode::OK, 0)
    );
    let prefs = a.get(PREFS, 1).await;
    assert_eq!(
        (prefs.status(), set_cookies(&prefs).len()),
        (StatusCode::OK, 0)
    );
    assert_eq!(max_age(&a.get("/api/v1/session?a=1", 1).await), 34_560_000);
}

/// However often it is used, a session ends at its absolute limit to the millisecond, and the
/// cookie never outlives that by a second or more.
#[tokio::test]
async fn no_cadence_of_use_moves_a_session_past_its_absolute_limit() {
    for (idle, absolute) in [
        (600, 3600),
        (3600, 3600),
        (43_200, 86_400),
        (604_800, 34_560_000),
    ] {
        let end = i64::try_from(absolute).unwrap() * 1000;
        let idle_ms = i64::try_from(idle).unwrap() * 1000;
        for step in [MIN, 7 * MIN + 13, idle_ms - MIN, idle_ms - 1] {
            let step = step.max(end / 400);
            let a = app(SessionLimits::new(idle, absolute).unwrap()).await;
            let mut now = 0;
            while now < end {
                a.set(now);
                let r = a.get(SESSION, 1).await;
                assert_eq!(r.status(), StatusCode::OK, "{idle} {absolute} {step} {now}");
                let left = end - now;
                assert!((left..left + 1000).contains(&(max_age(&r) * 1000)));
                assert!(a.times().await.unwrap().1 <= end);
                now += step;
            }
            a.set(end - 1);
            let last = a.get(SESSION, 1).await.status();
            assert_eq!(last, StatusCode::OK, "{idle} {absolute} {step}");
            a.set(end);
            assert_eq!(a.get(SESSION, 1).await.status(), StatusCode::UNAUTHORIZED);
        }
    }
}

/// Without an absolute limit, use inside the idle time keeps a session for years, over a clock
/// that keeps stepping back a little too.
#[tokio::test]
async fn use_inside_the_idle_time_never_ends_even_with_a_clock_that_steps_back() {
    for idle in [600u64, 43_200, 34_560_000] {
        let a = app(SessionLimits::new(idle, 0).unwrap()).await;
        let step = i64::try_from(idle).unwrap() * 1000 - 1;
        let mut now = 0;
        for i in 0..60 {
            now += step;
            a.set(now);
            assert_eq!(a.get(PREFS, 1).await.status(), StatusCode::OK, "{idle} {i}");
            let stored = a.times().await;
            a.set(now - step / 2);
            assert_eq!(
                a.get(SESSION, 1).await.status(),
                StatusCode::OK,
                "{idle} {i} back"
            );
            assert_eq!(a.times().await, stored, "a step back moves nothing");
        }
    }
}
