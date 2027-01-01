//! #446: the authentication store steps on the request-path handle (ADR 0009 section 5.2). Every
//! port method runs on the blocking pool behind the timed lock and the 0.5 s scoped busy timeout,
//! so the API's `STORE_STEP` bound is real against the real index. The lock wait runs on the fake
//! clock; the busy timeout is SQLite's own, so the only real time is the code's 0.5 s and a hang
//! guard. The second connection that holds the writer lock is `WriteLockHolder`.

use std::time::Instant;

use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, SessionStore, UserAdmin, UserStore,
};
use wardenlens_core::config::{AllowedOrigin, Environment};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord, SessionUse,
};
use wardenlens_core::user::{PasswordHash, Role, UserId, Username};
use wardenlens_index::{BUSY_TIMEOUT, WriteLockHolder};

use super::*;
use crate::wiring::SystemClock;
use wardenlens_core::user_change::{
    Actor, LastAdmin, OwnPassword, PasswordOrigin, UserChange, UserChangeError, UserRef,
};

/// The command line without `--force`.
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);

const HALF_SECOND: Duration = Duration::from_millis(500);
/// The one real-time upper bound of these tests: a step that meets a held writer ends after the
/// 0.5 s busy timeout, and without the scoped timeout it would take SQLite's 5 s, so a mutant that
/// drops it takes at least 5 s. 4.5 s sits under that floor and leaves 4 s of host load on top of
/// the 0.5 s. (The lower bounds are floors of the code's own wait and only grow with load.)
const STEP_CEILING: Duration = Duration::from_millis(4_500);
const PW: &str = "synthetic-pass-12";
/// Argon2id at the current cost (m = 65536, t = 3, p = 1) of [`PW`], made with the `argon2` crate.
const CURRENT_HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$BwcHBwcHBwcHBwcHBwcHBw$C8a9U7dUMjWJSgCT2jkM0bCjecMhqTa0YLU4Spo/eWI";
/// The same password at a lower cost, a hash the rehash replaces.
const OLD_HASH: &str =
    "$argon2id$v=19$m=8,t=1,p=1$BwcHBwcHBwcHBwcHBwcHBw$mj6aTXLJahH7iamslHMWIfh0NB+PxdSSxwJYCl2mROQ";
const T0: i64 = 1_700_000_000_000;

/// A fixture whose sleeper moves the fake clock by what it sleeps, and keeps the steps.
fn stepped() -> (Fixture, Arc<StepSleeper>) {
    let mut kept = None;
    let fx = Fixture::new(|clock| {
        let s = Arc::new(StepSleeper::new(clock));
        kept = Some(Arc::clone(&s));
        s
    });
    (fx, kept.unwrap())
}

fn total(steps: &[Duration]) -> Duration {
    steps.iter().sum()
}

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn name(s: &str) -> Username {
    Username::parse(s).unwrap()
}

fn hash(s: &str) -> PasswordHash {
    PasswordHash::new(s).unwrap()
}

fn digest(b: u8) -> SessionDigest {
    SessionDigest::from_bytes([b; 32])
}

impl Fixture {
    #[expect(
        clippy::used_underscore_binding,
        reason = "the fixture keeps its temporary directory alive in `_dir`"
    )]
    fn db_path(&self) -> std::path::PathBuf {
        self._dir.path().join("state").join("index.db")
    }

    fn add_user(&self, user: &str, stored: &str) -> UserId {
        self.background
            .lock_background()
            .add_user(
                &HOST,
                &NewUser {
                    name: name(user),
                    role: Role::Viewer,
                    password_hash: hash(stored),
                    now: at(T0),
                    password_origin: PasswordOrigin::Chosen,
                },
            )
            .unwrap()
    }

    fn holder(&self) -> WriteLockHolder {
        WriteLockHolder::acquire(&self.db_path()).unwrap()
    }
}

fn usage(d: &SessionDigest) -> SessionUse {
    SessionUse {
        digest: d.clone(),
        at: at(T0),
        ends_at: at(T0 + 1),
    }
}

fn login_insert(user: UserId, d: u8) -> LoginInsert {
    LoginInsert {
        session: SessionRecord::start(digest(d), user, at(T0 + 10), &SessionLimits::DEFAULT)
            .unwrap(),
        expected_password_changed_at: at(T0),
        revoke: None,
    }
}

// ---- the error mapping: one test per variant ---------------------------------------------------

#[test]
fn a_lock_that_ran_out_is_busy_and_a_failed_closure_is_unavailable() {
    use super::super::auth::request_error;
    assert_eq!(
        request_error(RequestError::Unavailable),
        AuthStoreError::Busy
    );
    assert_eq!(
        request_error(RequestError::Failed),
        AuthStoreError::Unavailable
    );
}

/// A change of alice by the command line, with the store error alone.
async fn change(ix: &SharedIndex, change: &UserChange) -> Result<(), AuthStoreError> {
    let alice = UserRef::Name(name("alice"));
    match UserAdmin::change(ix, &HOST, &alice, change, at(T0)).await {
        Ok(_) => Ok(()),
        Err(UserChangeError::Store(e)) => Err(e),
        Err(other) => panic!("{other:?}"),
    }
}

// ---- every port method goes through the timed lock ---------------------------------------------

/// With the index lock wedged, **every** method of the three ports gives up at 2 s of fake lock
/// time with `Busy` (a method that skipped the timed lock would not, and the closure would not
/// even start): one row per method.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one row per method of the three ports"
)]
async fn every_auth_port_method_gives_up_on_a_held_lock_at_two_seconds_with_busy() {
    let (fx, sleeper) = stepped();
    let uid = fx.add_user("alice", CURRENT_HASH);
    let held = fx.index.lock_background();
    let ix = &fx.index;
    let (n, h) = (name("alice"), hash(CURRENT_HASH));
    let d = digest(1);
    let login = login_insert(uid, 1);
    let prefs = UiPreferences::default();
    let password = UserChange::Password {
        hash: h.clone(),
        origin: PasswordOrigin::Chosen,
    };
    let own = OwnPassword {
        hash: h.clone(),
        expected_password_changed_at: at(T0),
        session: login.session.clone(),
    };
    let busy = Err::<(), _>(AuthStoreError::Busy);
    let rows: Vec<(&str, Result<(), AuthStoreError>)> = vec![
        ("users list", UserStore::list(ix).await.map(drop)),
        ("users find", UserStore::find(ix, uid).await.map(drop)),
        (
            "set_preferences",
            UserStore::set_preferences(ix, &d, uid, &prefs, at(T0))
                .await
                .map(drop),
        ),
        (
            "add",
            UserAdmin::add(
                ix,
                &HOST,
                &NewUser {
                    name: name("bob"),
                    role: Role::Viewer,
                    password_hash: h.clone(),
                    now: at(T0),
                    password_origin: PasswordOrigin::Chosen,
                },
            )
            .await
            .map(drop)
            .map_err(|e| match e {
                AddUserError::Store(s) => s,
                other => panic!("{other:?}"),
            }),
        ),
        ("set_password", change(ix, &password).await),
        ("set_role", change(ix, &UserChange::Role(Role::Admin)).await),
        ("enable", change(ix, &UserChange::Enable).await),
        ("disable", change(ix, &UserChange::Disable).await),
        ("delete user", change(ix, &UserChange::Delete).await),
        (
            "change_own_password",
            UserAdmin::change_own_password(ix, &d, &own, at(T0))
                .await
                .map(drop),
        ),
        (
            "rehash_password",
            UserAdmin::rehash_password(ix, &n, &h, &h).await.map(drop),
        ),
        ("sessions find", SessionStore::find(ix, &d).await.map(drop)),
        (
            "insert_for_login",
            SessionStore::insert_for_login(ix, &login, at(T0 + 10))
                .await
                .map(drop),
        ),
        (
            "delete session",
            SessionStore::delete(ix, &d).await.map(drop),
        ),
        (
            "flush_last_seen",
            SessionStore::flush_last_seen(ix, &[usage(&d)])
                .await
                .map(drop),
        ),
        (
            "count_active",
            SessionStore::count_active(ix, at(T0)).await.map(drop),
        ),
        (
            "prune_expired",
            SessionStore::prune_expired(ix, at(T0)).await.map(drop),
        ),
    ];
    assert_eq!(
        rows.len(),
        17,
        "every method of UserStore, UserAdmin and SessionStore"
    );
    for (label, got) in rows {
        assert_eq!(got, busy, "{label}");
    }
    // Each gave up after exactly 2 s of lock wait: 17 x 2 s on the fake clock.
    assert_eq!(total(&sleeper.steps()), 17 * Duration::from_secs(2));
    drop(held);
    assert_eq!(fx.outstanding(), 0);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

// ---- the busy timeout of the step, against a second connection ---------------------------------

/// A write step against a writer lock held by another connection (a CLI `user passwd`) ends in
/// `Busy` after the 0.5 s scoped busy timeout, not after SQLite's 5 s, and restores 5000 ms; the
/// same step succeeds once the writer is gone. One row per write method.
#[tokio::test]
async fn a_write_step_meeting_a_held_writer_is_busy_after_half_a_second_not_five() {
    let fx = Fixture::new(spin);
    let uid = fx.add_user("alice", OLD_HASH);
    let ix = fx.index.clone();
    let (n, old, new) = (name("alice"), hash(OLD_HASH), hash(CURRENT_HASH));
    let login = login_insert(uid, 1);
    let d = digest(1);
    let holder = fx.holder();
    for label in ["rehash", "preferences", "insert", "flush", "delete session"] {
        let started = Instant::now();
        let got: Result<(), AuthStoreError> = match label {
            "rehash" => UserAdmin::rehash_password(&ix, &n, &old, &new)
                .await
                .map(drop),
            "preferences" => {
                UserStore::set_preferences(&ix, &d, uid, &UiPreferences::default(), at(T0 + 10))
                    .await
                    .map(drop)
            }
            "insert" => SessionStore::insert_for_login(&ix, &login, at(T0 + 10))
                .await
                .map(drop),
            "flush" => SessionStore::flush_last_seen(&ix, &[usage(&d)]).await,
            _ => SessionStore::delete(&ix, &d).await.map(drop),
        };
        let took = started.elapsed();
        assert_eq!(got, Err(AuthStoreError::Busy), "{label}");
        assert!(took >= Duration::from_millis(400), "{label}: {took:?}");
        assert!(
            took < STEP_CEILING,
            "{label}: {took:?} is not the 0.5 s bound"
        );
        assert_eq!(
            fx.background.lock_background().busy_timeout().unwrap(),
            BUSY_TIMEOUT,
            "{label}: restored before the lock was released"
        );
    }
    // Nothing was written.
    let stored = UserStore::list(&ix).await.unwrap();
    assert_eq!(stored[0].password_hash.expose(), OLD_HASH);
    drop(holder);
    // The same steps work once the writer is gone.
    assert_eq!(
        UserAdmin::rehash_password(&ix, &n, &old, &new).await,
        Ok(ChangeOutcome::Changed)
    );
    assert_eq!(
        SessionStore::insert_for_login(&ix, &login, at(T0 + 10)).await,
        Ok(InsertOutcome::Inserted)
    );
    assert_eq!(fx.outstanding(), 0);
}

/// The composite bound of one step, 2 s lock wait then 0.5 s busy timeout: the index lock comes
/// free at 1.9 s of fake time, the writer lock of a second connection is still held, and the
/// insert ends `Busy` after the busy timeout (not at 2.5 s of lock wait, not at 5 s).
#[tokio::test]
async fn a_lock_freed_at_1_9_s_then_a_held_writer_ends_the_insert_in_busy_after_the_half_second() {
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (freed_tx, freed_rx) = std::sync::mpsc::channel::<()>();
    let freed_rx = Mutex::new(freed_rx);
    let release_tx = Mutex::new(release_tx);
    let released = Arc::new(AtomicUsize::new(0));
    let sleeper_released = Arc::clone(&released);
    let mut kept = None;
    let fx = Fixture::new(|clock| {
        let s = Arc::new(StepSleeper::with(clock, move |now| {
            if now >= Duration::from_millis(1900)
                && sleeper_released.fetch_add(1, Ordering::SeqCst) == 0
            {
                release_tx.lock().unwrap().send(()).unwrap();
                freed_rx.lock().unwrap().recv().unwrap();
            }
        }));
        kept = Some(Arc::clone(&s));
        s
    });
    let sleeper = kept.unwrap();
    let uid = fx.add_user("alice", CURRENT_HASH);
    let holder_thread = {
        let background = fx.background.clone();
        std::thread::spawn(move || {
            let guard = background.lock_background();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(guard);
            freed_tx.send(()).unwrap();
        })
    };
    held_rx.recv().unwrap();
    let writer = fx.holder();
    let started = Instant::now();
    let got = SessionStore::insert_for_login(&fx.index, &login_insert(uid, 1), at(T0 + 10)).await;
    let took = started.elapsed();
    holder_thread.join().unwrap();
    assert_eq!(got, Err(AuthStoreError::Busy));
    let waited = total(&sleeper.steps());
    assert!(
        waited >= Duration::from_millis(1900) && waited < Duration::from_secs(2),
        "the lock came free at 1.9 s: {waited:?}"
    );
    assert!(
        took >= Duration::from_millis(400),
        "then the busy timeout ran: {took:?}"
    );
    assert!(took < STEP_CEILING, "{took:?}");
    drop(writer);
    assert_eq!(
        fx.background.lock_background().busy_timeout().unwrap(),
        BUSY_TIMEOUT
    );
}

// ---- end to end: the login over the real accept loop's server, the real index ------------------

struct Stack {
    fx: Fixture,
    served: Served,
}

async fn stack(sleeper: impl FnOnce(&Arc<FakeClock>) -> Arc<dyn Sleeper>, stored: &str) -> Stack {
    let fx = Fixture::new(sleeper);
    fx.add_user("alice", stored);
    let config = wardenlens_api::SessionConfig {
        limits: SessionLimits::DEFAULT,
        allowed_origins: vec![AllowedOrigin::parse_header("http://127.0.0.1:8080").unwrap()],
        secure_origin: false,
        tls: false,
        environment: Environment::Production,
        ui_bundle: None,
        csrf_key: wardenlens_api::CsrfKey::from_bytes(&[3; 32]),
    };
    let router = wardenlens_api::router_with_sessions(
        Arc::new(fx.index.clone()),
        Directory::new(Vec::new()),
        Links::default(),
        NoStorage,
        fx.index.clone(),
        NoFiles,
        wardenlens_api::SessionPorts {
            users: fx.index.clone(),
            sessions: fx.index.clone(),
            config,
            clock: Arc::new(SystemClock),
            ui: None,
        },
    )
    .unwrap();
    // The accept loop does not provide the peer address until #447; the test supplies one.
    let peer: std::net::SocketAddr = "127.0.0.1:50000".parse().unwrap();
    let router = router.layer(axum::Extension(axum::extract::ConnectInfo(peer)));
    Stack {
        served: serve(router).await,
        fx,
    }
}

impl Served {
    /// `POST /api/v1/session` with the synthetic credentials: the status and the lower-cased head
    /// and body. A plain thread with kernel timeouts, as in `get`.
    async fn login(&self, user: &str, password: &str) -> (u16, String) {
        use std::io::{Read, Write};
        let addr = self.addr;
        let body = format!(r#"{{"username":"{user}","password":"{password}"}}"#);
        let req = format!(
            "POST /api/v1/session HTTP/1.1\r\nHost: x\r\nOrigin: http://127.0.0.1:8080\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let run = || -> std::io::Result<Vec<u8>> {
                let mut s = std::net::TcpStream::connect_timeout(&addr, HANG)?;
                s.set_read_timeout(Some(HANG))?;
                s.set_write_timeout(Some(HANG))?;
                s.write_all(req.as_bytes())?;
                let mut buf = Vec::new();
                s.read_to_end(&mut buf)?;
                Ok(buf)
            };
            let _ = tx.send(run());
        });
        let buf = rx
            .await
            .expect("the watchdog thread ended")
            .expect("hang guard: the login did not answer");
        let text = String::from_utf8_lossy(&buf).to_lowercase();
        let status = text.split(' ').nth(1).unwrap().parse().unwrap();
        (status, text)
    }
}

fn sessions_of(fx: &Fixture) -> i64 {
    wardenlens_index::session_rows(&fx.db_path()).unwrap()
}

/// The whole login against the real index: healthy first (200, a session row), then with another
/// connection holding the writer lock the insert step ends `Busy` and the answer is a `503` with
/// `Retry-After: 5` after about the hash plus 0.5 s, **not** the 10 s backstop, with no session
/// row and no counted failure; once the writer is gone the same login succeeds.
#[tokio::test]
async fn a_login_against_a_held_writer_is_503_at_the_busy_timeout_and_never_a_failure() {
    let s = stack(spin, CURRENT_HASH).await;
    let (status, text) = s.served.login("alice", PW).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(sessions_of(&s.fx), 1);
    let holder = s.fx.holder();
    // Five logins with the right password, every one a server-side failure: each is a `503`
    // within the step bound, none writes a row, and none is a counted failure. The pair limit is
    // 5, so a counted failure (an insert error resolved as `Failure`) would make the login after
    // the release a `429`, not a `200`.
    for i in 0..5 {
        let started = Instant::now();
        let (status, text) = s.served.login("alice", PW).await;
        let took = started.elapsed();
        assert_eq!(status, 503, "#{i}: {text}");
        assert!(text.contains("retry-after: 5"), "#{i}: {text}");
        assert!(took >= HALF_SECOND, "#{i}: the busy timeout ran: {took:?}");
        assert!(took < STEP_CEILING, "#{i}: {took:?} is not the step bound");
    }
    assert_eq!(sessions_of(&s.fx), 1, "no row was written");
    drop(holder);
    let (status, text) = s.served.login("alice", PW).await;
    assert_eq!(status, 200, "after five server-side failures: {text}");
    assert_eq!(
        s.fx.background.lock_background().busy_timeout().unwrap(),
        BUSY_TIMEOUT
    );
    s.served.stop().await;
}

/// The user read of a login is a store step too: with the index lock wedged it ends at 2 s of
/// lock wait (fake clock) in a `503` with `Retry-After: 5`, not a hang.
#[tokio::test]
async fn a_login_against_a_wedged_index_lock_is_503_after_two_seconds_of_lock_wait() {
    let mut kept = None;
    let s = stack(
        |clock| {
            let sl = Arc::new(StepSleeper::new(clock));
            kept = Some(Arc::clone(&sl));
            sl
        },
        CURRENT_HASH,
    )
    .await;
    let sleeper = kept.unwrap();
    let held = s.fx.index.lock_background();
    let before = sleeper.steps().len();
    let (status, text) = s.served.login("alice", PW).await;
    assert_eq!(status, 503, "{text}");
    assert!(text.contains("retry-after: 5"), "{text}");
    assert_eq!(total(&sleeper.steps()[before..]), Duration::from_secs(2));
    drop(held);
    let (status, _) = s.served.login("alice", PW).await;
    assert_eq!(status, 200, "after the release");
    s.served.stop().await;
}

/// A login whose stored hash is old rehashes best effort: against a held writer the rehash step
/// is `Busy` and ignored, but the insert after it is `Busy` too, so the answer is `503` with the
/// old hash untouched; with the writer gone the same login rehashes and succeeds.
#[tokio::test]
async fn the_rehash_on_login_meets_a_held_writer_and_leaves_the_old_hash() {
    let s = stack(spin, OLD_HASH).await;
    let holder = s.fx.holder();
    let (status, text) = s.served.login("alice", PW).await;
    assert_eq!(status, 503, "{text}");
    let stored = UserStore::list(&s.fx.index).await.unwrap();
    assert_eq!(stored[0].password_hash.expose(), OLD_HASH);
    drop(holder);
    let (status, text) = s.served.login("alice", PW).await;
    assert_eq!(status, 200, "{text}");
    let stored = UserStore::list(&s.fx.index).await.unwrap();
    assert_ne!(stored[0].password_hash.expose(), OLD_HASH, "rehashed");
    s.served.stop().await;
}

/// #879: an admin's list of users does not wait behind callers who are not known yet, and the list
/// for the snapshot of the logins does not take a place of the known ones.
#[tokio::test(start_paused = true)]
async fn the_list_of_an_admin_works_while_the_share_before_the_login_is_taken() {
    let (fx, _) = stepped();
    fx.add_user("alice", CURRENT_HASH);
    let pre = fx.index.cell.preauth_permits();
    let flood: Vec<_> = (0..pre.available_permits())
        .map(|_| Arc::clone(&pre).try_acquire_owned().unwrap())
        .collect();
    let wait = Duration::from_secs(30);
    let list = tokio::time::timeout(wait, fx.index.list_authenticated()).await;
    assert_eq!(list.expect("a place for a known caller").unwrap().len(), 1);
    let plain = tokio::time::timeout(wait, UserStore::list(&fx.index)).await;
    assert!(!matches!(plain, Ok(Ok(_))), "{plain:?}");
    drop(flood);
    assert_eq!(UserStore::list(&fx.index).await.unwrap().len(), 1);
}
