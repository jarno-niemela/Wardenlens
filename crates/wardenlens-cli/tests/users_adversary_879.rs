//! #879, adversary round 1: the user routes over the public router and a real index. The admin's
//! session ends in every way between the check of a request and its write; fresh tokens that belong
//! to something else; a client that goes away; and no secret in the files of the index. Each answer
//! must be one that `docs/openapi.json` names. Synthetic names and passwords only.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "test code: helpers outside #[test] fns"
)]

use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::Request;
use hyper::service::Service as _;
use hyper_util::service::TowerToHyperService;
use serde_json::{Value, json};
use tokio::sync::oneshot;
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
use wardenlens_core::storage::{
    OpenedSegment, SegmentCursor, SegmentFiles, SegmentId, SegmentListError, SegmentLister,
    SegmentOpenError, SegmentPage, StorageSnapshot, StorageStatus, StorageStatusError,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, LastAdmin, OwnPassword, PasswordOrigin, UserChange, UserChangeError, UserChangeOutcome,
    UserRef,
};
use wardenlens_index::{Index, TokenIndex};

const HOST: Actor = Actor::CommandLine(LastAdmin::MayGo);
const T0: i64 = 1_700_000_000_000;
const PW: &str = "synthetic-pass-word-1";
const NEW: &str = "synthetic-own-pass-7";
const ORIGIN_OK: &str = "https://nvr.example";
const SESSION: &str = "/api/v1/session";
const VERIFY: &str = "/api/v1/session/verify";
const USERS: &str = "/api/v1/users";
const OWN: &str = "/api/v1/me/password";
const KEEP: &str = r#"{"remove_passkeys":false,"revoke_keys":false}"#;
/// A hang guard only.
const HANG: Duration = Duration::from_secs(300);

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn name(s: &str) -> Username {
    Username::parse(s).unwrap()
}

/// One real hash of `PW` for all users: hashing is the slow part.
fn hash() -> PasswordHash {
    static HASH: OnceLock<PasswordHash> = OnceLock::new();
    let made = || wardenlens_api::hash_new_password(&PW.to_owned().into()).unwrap();
    HASH.get_or_init(made).clone()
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

/// What happens just before the next write of a change.
#[derive(Debug, Clone, Copy)]
enum End {
    Expired,
    Password,
    Role,
    Disable,
    Delete,
}

/// Tells the test that the write is next, and waits for its word.
type Stop = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// The real index. `end` and `stop` each happen once, before the next write of a change.
#[derive(Clone)]
struct Store {
    index: Arc<TokenIndex>,
    end: Arc<Mutex<Option<End>>>,
    stop: Arc<Mutex<Option<Stop>>>,
    /// Told when an own password change has returned.
    written: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    /// The count of logins fails.
    no_count: Arc<AtomicBool>,
}

impl Store {
    /// Ends the session of `ann`, as the host or another admin does.
    async fn before_write(&self) {
        let stop = self.stop.lock().unwrap().take();
        if let Some((here, go)) = stop {
            here.send(()).unwrap();
            go.await.unwrap();
        }
        let Some(end) = self.end.lock().unwrap().take() else {
            return;
        };
        let change = match end {
            End::Expired => {
                let gone = SessionStore::prune_expired(&*self.index, UnixMs::MAX).await;
                assert!(gone.unwrap() > 0);
                return;
            }
            End::Password => UserChange::Password {
                hash: hash(),
                origin: PasswordOrigin::Chosen,
            },
            End::Role => UserChange::Role(Role::Viewer),
            End::Disable => UserChange::Disable,
            End::Delete => UserChange::Delete,
        };
        let ann = UserRef::Name(name("ann"));
        let done = UserAdmin::change(&*self.index, &HOST, &ann, &change, at(T0)).await;
        assert_eq!(done.unwrap(), UserChangeOutcome::Changed);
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
        self.before_write().await;
        self.index.add(actor, user).await
    }
    async fn change(
        &self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> Result<UserChangeOutcome, UserChangeError> {
        self.before_write().await;
        self.index.change(actor, user, change, now).await
    }
    async fn change_own_password(
        &self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        self.before_write().await;
        let done = self.index.change_own_password(session, new, now).await;
        if let Some(tell) = self.written.lock().unwrap().take() {
            let _ = tell.send(());
        }
        done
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
        self.index.flush_last_seen(seen).await
    }
    async fn count_active(&self, now: UnixMs) -> Result<Vec<(UserId, u32)>, AuthStoreError> {
        if self.no_count.load(Ordering::SeqCst) {
            return Err(AuthStoreError::Busy);
        }
        self.index.count_active(now).await
    }
    async fn prune_expired(&self, now: UnixMs) -> Result<u64, AuthStoreError> {
        self.index.prune_expired(now).await
    }
}

// ---- harness ----

#[derive(Clone)]
struct App {
    dir: Arc<tempfile::TempDir>,
    service: TowerToHyperService<Router>,
    store: Store,
}

struct Answer {
    status: u16,
    cookies: Vec<String>,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap()
    }
    fn error(&self) -> (u16, String) {
        let code = self.json()["error"].as_str().unwrap().to_owned();
        (self.status, code)
    }
}

/// What a page holds. Each has an address of its own, because one address checks one password at a
/// time.
#[derive(Clone)]
struct Page {
    cookie: String,
    csrf: String,
    fresh: String,
    peer: u8,
}

/// The admins ann (1) and ada (2) and the viewer vic (3), all with the password `PW`.
async fn app() -> App {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let index = Arc::new(TokenIndex::new(
        Index::open(&dir.path().join("index.db")).unwrap(),
    ));
    for (n, role) in [
        ("ann", Role::Admin),
        ("ada", Role::Admin),
        ("vic", Role::Viewer),
    ] {
        let user = NewUser {
            name: name(n),
            role,
            password_hash: hash(),
            now: at(T0),
            password_origin: PasswordOrigin::Chosen,
        };
        index.add(&HOST, &user).await.unwrap();
    }
    let store = Store {
        index: Arc::clone(&index),
        end: Arc::default(),
        stop: Arc::default(),
        written: Arc::default(),
        no_count: Arc::default(),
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
                limits: SessionLimits::DEFAULT,
                allowed_origins: vec![AllowedOrigin::parse_header(ORIGIN_OK).unwrap()],
                secure_origin: true,
                tls: true,
                environment: Environment::Production,
                ui_bundle: None,
                csrf_key: CsrfKey::from_bytes(&[9; 32]),
            },
            clock: Arc::new(FakeClock(AtomicI64::new(T0))),
            ui: None,
        },
    )
    .unwrap();
    App {
        dir: Arc::new(dir),
        service: TowerToHyperService::new(router),
        store,
    }
}

/// Whether the document names this answer of this route.
fn is_documented(method: &str, path: &str, status: u16) -> bool {
    static DOC: OnceLock<Value> = OnceLock::new();
    let doc = DOC
        .get_or_init(|| serde_json::from_str(include_str!("../../../docs/openapi.json")).unwrap());
    let pattern: Vec<&str> = path
        .split('/')
        .map(|part| {
            if part.bytes().all(|b| b.is_ascii_digit()) && !part.is_empty() {
                "{id}"
            } else {
                part
            }
        })
        .collect();
    let route = &doc["paths"][pattern.join("/")][method.to_lowercase()];
    !route["responses"][status.to_string()].is_null()
}

impl App {
    async fn send(
        &self,
        page: Option<&Page>,
        peer: u8,
        method: &str,
        path: &str,
        fresh: &[&str],
        body: &str,
    ) -> Answer {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("origin", ORIGIN_OK)
            .header("content-type", "application/json")
            .header("content-length", body.len());
        if let Some(p) = page {
            req = req
                .header("cookie", &p.cookie)
                .header("x-wardenlens-csrf", &p.csrf);
        }
        for token in fresh {
            req = req.header("x-wardenlens-fresh", *token);
        }
        let mut req = req.body(Body::from(body.to_owned())).unwrap();
        let from = SocketAddr::from(([192, 0, 2, peer], 4000));
        req.extensions_mut().insert(ConnectInfo(from));
        let resp = self.service.call(req).await.unwrap();
        let status = resp.status().as_u16();
        assert!(
            is_documented(method, path, status),
            "{method} {path} {status} is not in docs/openapi.json"
        );
        let cookies = resp.headers().get_all("set-cookie").iter();
        let cookies = cookies.map(|v| v.to_str().unwrap().to_owned()).collect();
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        Answer {
            status,
            cookies,
            text: String::from_utf8(bytes.to_vec()).unwrap(),
        }
    }

    async fn login(&self, user: &str, password: &str, peer: u8) -> Answer {
        let body = json!({ "username": user, "password": password }).to_string();
        self.send(None, peer, "POST", SESSION, &[], &body).await
    }

    async fn page(&self, user: &str, password: &str, peer: u8) -> Page {
        page_of(&self.login(user, password, peer).await, peer)
    }

    /// A request of the page with its own fresh token.
    async fn by(&self, p: &Page, method: &str, path: &str, body: &str) -> Answer {
        let fresh = [p.fresh.as_str()];
        self.send(Some(p), p.peer, method, path, &fresh, body).await
    }

    async fn change_own(&self, p: &Page, current: &str, new: &str) -> Answer {
        let body = json!({
            "current": current, "new": new, "remove_passkeys": false, "revoke_keys": false,
        });
        self.by(p, "POST", OWN, &body.to_string()).await
    }

    async fn is_in(&self, p: &Page) -> bool {
        match self.by(p, "GET", SESSION, "").await.status {
            200 => true,
            401 => false,
            other => panic!("{other}"),
        }
    }

    /// Every user with their hash, and how many logins each has.
    async fn state(&self) -> String {
        let users = UserStore::list(&*self.store.index).await.unwrap();
        let logins = self.store.index.count_active(at(T0)).await.unwrap();
        let users: Vec<_> = users
            .iter()
            .map(|u| format!("{u:?} {}", u.password_hash.expose()))
            .collect();
        format!("{users:?} {logins:?}")
    }
}

fn page_of(a: &Answer, peer: u8) -> Page {
    assert_eq!(a.status, 200, "{}", a.text);
    let body = a.json();
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    Page {
        cookie: a.cookies[0].split(';').next().unwrap().to_owned(),
        csrf: text(&body["csrf_token"]),
        fresh: text(&body["fresh"]["fresh_token"]),
        peer,
    }
}

const CHANGES: [(&str, &str, &str); 5] = [
    ("POST", USERS, r#"{"name":"new","role":"admin"}"#),
    ("PATCH", "/api/v1/users/3", r#"{"role":"admin"}"#),
    ("PATCH", "/api/v1/users/2", r#"{"disabled":true}"#),
    ("DELETE", "/api/v1/users/2", ""),
    ("POST", "/api/v1/users/2/password", KEEP),
];

// ---- attacks ----

/// The request has passed every check of the layer; then the admin's rights end, then it writes.
#[tokio::test]
async fn a_change_whose_admin_is_ended_before_the_write_is_401_and_writes_nothing() {
    let ends = [
        End::Expired,
        End::Password,
        End::Role,
        End::Disable,
        End::Delete,
    ];
    for (nth, end) in ends.into_iter().enumerate() {
        for (n, (method, path, body)) in CHANGES.into_iter().enumerate() {
            // Each end with one change and each change with one end: a login is slow.
            if n != nth && !matches!(end, End::Disable) {
                continue;
            }
            let a = app().await;
            let ann = a.page("ann", PW, 1).await;
            *a.store.end.lock().unwrap() = Some(end);
            let r = a.by(&ann, method, path, body).await;
            let label = format!("{end:?} {method} {path}");
            assert!(a.store.end.lock().unwrap().is_none(), "{label}: raced");
            assert_eq!(r.error(), (401, "unauthorized".to_owned()), "{label}");
            assert!(r.cookies.is_empty(), "{label}: the cookie stays");
            let left = UserStore::list(&*a.store.index).await.unwrap();
            assert!(left.iter().all(|u| u.name.as_str() != "new"), "{label}");
            let of = |n: &str| left.iter().find(|u| u.name.as_str() == n).unwrap();
            assert_eq!(of("vic").role, Role::Viewer, "{label}");
            let ada = of("ada");
            assert!(!ada.disabled && !ada.must_change_password, "{label}");
            assert_eq!(ada.password_hash.expose(), hash().expose(), "{label}");
            assert!(!a.is_in(&ann).await, "{label}");
        }
    }
}

/// A token counts for one session only, once in the request, and exactly as it was given.
#[tokio::test]
async fn no_other_fresh_token_opens_a_change() {
    let a = app().await;
    let ann = a.page("ann", PW, 1).await;
    let ann2 = a.page("ann", PW, 2).await;
    let ada = a.page("ada", PW, 3).await;
    let vic = a.page("vic", PW, 4).await;
    let verify = json!({ "password": PW }).to_string();
    let newer = a.by(&ann, "POST", VERIFY, &verify).await.json();
    let newer = newer["fresh_token"].as_str().unwrap().to_owned();
    assert_ne!(newer, ann.fresh);
    let padded = format!("{newer}=");
    let quoted = format!("\"{newer}\"");
    let (low, short) = (newer.to_lowercase(), &newer[..42]);
    let before = a.state().await;
    let sets: [&[&str]; 13] = [
        &[],
        &[""],
        &[&ann.fresh],
        &[&ann2.fresh],
        &[&ada.fresh],
        &[&vic.fresh],
        &[&newer, &newer],
        &[&newer, "x"],
        &[&padded],
        &[&quoted],
        &[&low],
        &[short],
        &[&ann.csrf],
    ];
    for fresh in sets {
        for (method, path, body) in CHANGES {
            let r = a.send(Some(&ann), 1, method, path, fresh, body).await;
            let want = (403, "fresh_check_required".to_owned());
            assert_eq!(r.error(), want, "{method} {path} {fresh:?}");
        }
    }
    // A viewer with an own fresh token, and with the cookie of nobody.
    for (method, path, body) in CHANGES {
        let r = a.by(&vic, method, path, body).await;
        assert_eq!(r.error(), (403, "forbidden".to_owned()));
        let r = a.send(None, 5, method, path, &[&newer], body).await;
        assert_eq!(r.error(), (401, "unauthorized".to_owned()));
    }
    assert_eq!(a.state().await, before);
    let good = a
        .send(Some(&ann), 1, "DELETE", "/api/v1/users/3", &[&newer], "")
        .await;
    assert_eq!(good.status, 204);
}

/// An admin who is reset keeps nothing: neither the old page nor the token. With the generated
/// password, which gives a fresh check at once, nothing but the own password can be changed.
#[tokio::test]
async fn an_admin_with_a_generated_password_changes_nobody_before_their_own_password() {
    let a = app().await;
    let ann = a.page("ann", PW, 1).await;
    let ada = a.page("ada", PW, 2).await;
    let reset = a.by(&ann, "POST", "/api/v1/users/2/password", KEEP).await;
    let generated = reset.json()["password"].as_str().unwrap().to_owned();
    assert!(!a.is_in(&ada).await);
    let marked = a.page("ada", &generated, 2).await;
    let before = a.state().await;
    for (method, path, body) in [
        ("POST", USERS, r#"{"name":"new","role":"admin"}"#),
        ("PATCH", "/api/v1/users/1", r#"{"disabled":true}"#),
        ("DELETE", "/api/v1/users/1", ""),
        ("POST", "/api/v1/users/1/password", KEEP),
        ("GET", USERS, ""),
        ("GET", "/api/v1/users/1/access", ""),
    ] {
        let r = a.by(&marked, method, path, body).await;
        let want = (403, "password_change_required".to_owned());
        assert_eq!(r.error(), want, "{method} {path}");
        // The old page, with the token it had.
        let r = a.by(&ada, method, path, body).await;
        assert_eq!(r.error(), (401, "unauthorized".to_owned()));
    }
    // The generated password again is no change.
    let same = a.change_own(&marked, &generated, &generated).await;
    assert_eq!(same.error(), (422, "invalid_password".to_owned()));
    assert_eq!(a.state().await, before);
    let own = page_of(&a.change_own(&marked, &generated, NEW).await, 2);
    // The token of the login before does not go over to the new session.
    let old_token = [marked.fresh.as_str()];
    let path = "/api/v1/users/3";
    let r = a.send(Some(&own), 2, "DELETE", path, &old_token, "").await;
    assert_eq!(r.error(), (403, "fresh_check_required".to_owned()));
    assert_eq!(a.by(&own, "DELETE", path, "").await.status, 204);
}

/// Two pages of one user change the password at once: one wins, the other is logged out, and only
/// the password of the winner works.
#[tokio::test]
async fn of_two_own_changes_at_once_one_wins_and_the_other_page_is_logged_out() {
    for _ in 0..3 {
        let a = app().await;
        let one = a.page("vic", PW, 1).await;
        let two = a.page("vic", PW, 2).await;
        let (first, second) = ("synthetic-first-pass", "synthetic-second-pass");
        let (r1, r2) = tokio::join!(
            a.change_own(&one, PW, first),
            a.change_own(&two, PW, second)
        );
        let (won, lost, good, bad) = if r1.status == 200 {
            (r1, r2, first, second)
        } else {
            (r2, r1, second, first)
        };
        assert_eq!(lost.error(), (401, "unauthorized".to_owned()));
        assert_eq!(lost.cookies, Vec::<String>::new());
        let new = page_of(&won, 1);
        assert!(a.is_in(&new).await && !a.is_in(&one).await && !a.is_in(&two).await);
        assert_eq!(a.login("vic", bad, 3).await.status, 401);
        assert_eq!(a.login("vic", PW, 3).await.status, 401);
        assert_eq!(a.login("vic", good, 3).await.status, 200);
    }
}

/// The page goes away while its own password is about to be written. The change is made whole: the
/// new password works, no old login does, and the place in the queue is free again.
#[tokio::test]
async fn a_page_that_goes_away_during_its_own_change_leaves_a_whole_change() {
    let a = app().await;
    let vic = a.page("vic", PW, 1).await;
    let other = a.page("vic", PW, 2).await;
    let (here, reached) = oneshot::channel();
    let (go, wait) = oneshot::channel();
    let (tell, written) = oneshot::channel();
    *a.store.stop.lock().unwrap() = Some((here, wait));
    *a.store.written.lock().unwrap() = Some(tell);
    let page = {
        let (a, vic) = (a.clone(), vic.clone());
        tokio::spawn(async move { a.change_own(&vic, PW, NEW).await.status })
    };
    tokio::time::timeout(HANG, reached).await.unwrap().unwrap();
    page.abort();
    assert!(page.await.unwrap_err().is_cancelled());
    go.send(()).unwrap();
    tokio::time::timeout(HANG, written).await.unwrap().unwrap();
    assert!(!a.is_in(&vic).await && !a.is_in(&other).await);
    assert_eq!(a.login("vic", PW, 3).await.status, 401);
    let again = a.page("vic", NEW, 1).await;
    assert!(a.is_in(&again).await);
}

/// Neither a password nor a token is in the files of the index, also not in the write-ahead log.
#[tokio::test]
async fn no_password_or_token_is_written_to_the_index() {
    let a = app().await;
    let ann = a.page("ann", PW, 1).await;
    let added = a
        .by(&ann, "POST", USERS, r#"{"name":"new","role":"viewer"}"#)
        .await
        .json();
    let reset = a
        .by(&ann, "POST", "/api/v1/users/3/password", KEEP)
        .await
        .json();
    let text = |v: &Value| v["password"].as_str().unwrap().to_owned();
    let own = page_of(&a.change_own(&ann, PW, NEW).await, 1);
    let cookie = own.cookie.split_once('=').unwrap().1;
    let secrets = [
        text(&added),
        text(&reset),
        NEW.to_owned(),
        PW.to_owned(),
        own.fresh.clone(),
        own.csrf.clone(),
        cookie.to_owned(),
    ];
    let mut bytes = 0;
    for file in std::fs::read_dir(a.dir.path()).unwrap() {
        let data = std::fs::read(file.unwrap().path()).unwrap();
        bytes += data.len();
        for secret in &secrets {
            let found = data.windows(secret.len()).any(|w| w == secret.as_bytes());
            assert!(!found, "a secret is in the files of the index");
        }
    }
    assert!(bytes > 4096);
    let list = a.by(&own, "GET", USERS, "").await.text;
    assert!(secrets.iter().all(|s| !list.contains(s)) && !list.contains("argon2"));
}

/// The user is disabled, and only the count of logins for the answer cannot be read. The answer must
/// not be the `503` that everywhere else means that nothing was changed.
#[tokio::test]
async fn a_change_that_was_made_is_not_answered_as_unavailable() {
    let a = app().await;
    let ann = a.page("ann", PW, 1).await;
    a.store.no_count.store(true, Ordering::SeqCst);
    let r = a
        .by(&ann, "PATCH", "/api/v1/users/3", r#"{"disabled":true}"#)
        .await;
    let users = UserStore::list(&*a.store.index).await.unwrap();
    let is_made = users[2].disabled;
    assert_eq!(r.status == 200, is_made, "{} {}", r.status, r.text);
}
