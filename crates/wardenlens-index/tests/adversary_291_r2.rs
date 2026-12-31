//! Adversarial tests for #291 round 2 (PR #436): two handles on one file, the edge of the
//! password-time guard, and the index's expiry rule against core's `SessionRecord::state`.
//! Synthetic data on temp databases only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use rusqlite::Connection;
use wardenlens_core::auth_store::{AuthStoreError, ChangeOutcome, NewUser, UserAdmin, UserStore};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserId, Username};
use wardenlens_core::user_change::{
    Actor, LastAdmin, PasswordOrigin, UserChange, UserChangeError, UserChangeOutcome, UserRef,
};
use wardenlens_index::{Index, IndexError, TokenIndex};

/// The command line without `--force`.
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);

const T0: i64 = 1_700_000_000_000;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";
const HASH2: &str = "$argon2id$v=19$m=65536,t=3,p=1$b3RoZXJzYWx0b3RoZXI$b3RoZXJoYXNob3RoZXJoYXNo";

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture() -> Fx {
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = d.path().join("index.db");
    Fx { _dir: d, path }
}

fn raw(p: &Path) -> Connection {
    Connection::open(p).unwrap()
}

fn count(p: &Path, sql: &str) -> i64 {
    raw(p).query_row(sql, [], |r| r.get(0)).unwrap()
}

fn auth_gen(p: &Path) -> i64 {
    count(p, "SELECT n FROM auth_generation")
}

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn uname(s: &str) -> Username {
    Username::parse(s).unwrap()
}

fn new_user(name: &str, now: i64) -> NewUser {
    NewUser {
        name: uname(name),
        role: Role::Viewer,
        password_hash: PasswordHash::new(HASH).unwrap(),
        now: at(now),
        password_origin: PasswordOrigin::Chosen,
    }
}

fn dg(b: u16) -> SessionDigest {
    let mut d = [0x5Au8; 32];
    d[0] = (b >> 8) as u8;
    d[1] = (b & 0xff) as u8;
    SessionDigest::from_bytes(d)
}

fn login(user: UserId, digest: u16, now: i64, pca: i64, revoke: Option<u16>) -> LoginInsert {
    LoginInsert {
        session: SessionRecord::start(dg(digest), user, at(now), &SessionLimits::DEFAULT).unwrap(),
        expected_password_changed_at: at(pca),
        revoke: revoke.map(dg),
    }
}

fn sign_in(idx: &mut Index, user: UserId, digest: u16, now: i64, pca: i64) {
    let r = idx
        .insert_session_for_login(&login(user, digest, now, pca, None), at(now))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted, "digest {digest}");
}

fn has(idx: &Index, digest: u16) -> bool {
    idx.find_session(&dg(digest)).unwrap().is_some()
}

fn ready<F: Future>(f: F) -> F::Output {
    match pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("not ready"),
    }
}

fn idle_ms() -> i64 {
    i64::try_from(SessionLimits::DEFAULT.idle().as_millis()).unwrap()
}

// ---- two handles on one file (the CLI and the server) ----

/// The CLI's `user passwd` commits on its own connection between the server's verify and insert.
/// The server's insert (stale `password_changed_at`) inserts nothing and, in the same
/// transaction, prunes, revokes and evicts nothing.
#[test]
fn a_passwd_on_another_handle_makes_the_stale_login_insert_and_change_nothing() {
    let f = fixture();
    let mut server = Index::open(&f.path).unwrap();
    let alice = server.add_user(&HOST, &new_user("alice", T0)).unwrap();
    let bob = server.add_user(&HOST, &new_user("bob", T0)).unwrap();
    // An expired session of bob's (would be pruned by an applied login) and a live one of bob's
    // that the login presents (would be revoked by an applied login).
    // Session 1 goes in raw after 2, since 2's own login would prune it.
    sign_in(&mut server, bob, 2, T0 + 2 * idle_ms(), T0);
    raw(&f.path)
        .execute(
            "INSERT INTO sessions VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![
                dg(1).as_bytes().as_slice(),
                bob.get(),
                T0,
                T0 + 3 * idle_ms()
            ],
        )
        .unwrap();
    // A second process's `user passwd` (a second `Index` in this process is refused).
    raw(&f.path)
        .execute(
            "UPDATE users SET password_hash = ?1, password_changed_at_ms = ?2 WHERE name = 'alice'",
            rusqlite::params![HASH2, T0 + 1],
        )
        .unwrap();
    let g = auth_gen(&f.path);
    let now = T0 + 2 * idle_ms() + 5;
    let r = server
        .insert_session_for_login(&login(alice, 9, now, T0, Some(2)), at(now))
        .unwrap();
    assert_eq!(r, InsertOutcome::UserChanged);
    assert!(!has(&server, 9));
    assert!(has(&server, 1), "expired session pruned by a refused login");
    assert!(
        has(&server, 2),
        "presented session revoked by a refused login"
    );
    assert_eq!(auth_gen(&f.path), g, "a refused login moved the generation");
    // The fresh value read through the other handle works.
    let pca = server
        .find_user(alice)
        .unwrap()
        .unwrap()
        .password_changed_at
        .as_i64();
    assert_eq!(pca, T0 + 1);
    sign_in(&mut server, alice, 10, now, pca);
}

/// A `user delete` then `user add` of the same name: a login holding the
/// old id and an identical `password_changed_at` (same creation millisecond) is refused, and the
/// recreated user starts with no sessions.
#[test]
fn a_deleted_and_recreated_name_does_not_accept_a_login_for_the_old_id() {
    let f = fixture();
    let mut server = Index::open(&f.path).unwrap();
    let old = server.add_user(&HOST, &new_user("carol", T0)).unwrap();
    sign_in(&mut server, old, 1, T0, T0);
    assert_eq!(
        server
            .change_user(
                &HOST,
                &UserRef::Name(uname("carol")),
                &UserChange::Delete,
                at(T0)
            )
            .unwrap(),
        UserChangeOutcome::Changed
    );
    let new = server.add_user(&HOST, &new_user("carol", T0)).unwrap();
    assert_ne!(old, new, "id reused");
    assert!(!has(&server, 1));
    let r = server
        .insert_session_for_login(&login(old, 2, T0, T0, None), at(T0))
        .unwrap();
    assert_eq!(r, InsertOutcome::UserChanged);
    assert_eq!(count(&f.path, "SELECT count(*) FROM sessions"), 0);
}

/// A disable from another connection blocks the login on the server handle, even though the
/// `password_changed_at` the login read is still current.
#[test]
fn a_disable_on_another_handle_blocks_a_login_with_a_current_password_time() {
    let f = fixture();
    let mut server = Index::open(&f.path).unwrap();
    let u = server.add_user(&HOST, &new_user("dave", T0)).unwrap();
    // A second process's `user disable` (raw: a second `Index` in this process is refused).
    raw(&f.path)
        .execute("UPDATE users SET disabled = 1 WHERE name = 'dave'", [])
        .unwrap();
    let r = server
        .insert_session_for_login(&login(u, 1, T0, T0, None), at(T0))
        .unwrap();
    assert_eq!(r, InsertOutcome::UserChanged);
    assert!(!has(&server, 1));
}

// ---- the password-time guard at the edge ----

/// One below the last storable instant: the change lands exactly on `UnixMs::MAX` and is
/// readable; the next one is refused, keeps the sessions, the hash and the generation.
#[test]
fn set_password_one_below_max_lands_on_max_and_the_next_is_refused_without_side_effects() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("erin", T0)).unwrap();
    let max = UnixMs::MAX.as_i64();
    raw(&f.path)
        .execute(
            "UPDATE users SET password_changed_at_ms = ?1 WHERE name = 'erin'",
            [max - 1],
        )
        .unwrap();
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("erin")),
            &UserChange::Password {
                hash: PasswordHash::new(HASH).unwrap(),
                origin: PasswordOrigin::Chosen
            },
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Changed
    );
    let rec = idx.find_user(u).unwrap().unwrap();
    assert_eq!(rec.password_changed_at, UnixMs::MAX);
    sign_in(&mut idx, u, 1, T0, max);
    let g = auth_gen(&f.path);
    let err = idx
        .change_user(
            &HOST,
            &UserRef::Name(uname("erin")),
            &UserChange::Password {
                hash: PasswordHash::new(HASH2).unwrap(),
                origin: PasswordOrigin::Chosen,
            },
            UnixMs::MAX,
        )
        .unwrap_err();
    assert!(matches!(err, IndexError::PasswordTimeExhausted), "{err:?}");
    assert!(has(&idx, 1), "a refused change deleted the session");
    assert_eq!(
        auth_gen(&f.path),
        g,
        "a refused change moved the generation"
    );
    let rec = idx.find_user(u).unwrap().unwrap();
    assert_eq!(
        rec.password_hash.expose(),
        HASH,
        "a refused change wrote the hash"
    );
    assert_eq!(idx.list_users().unwrap().len(), 1);
}

/// The port maps the refusal to a store error, never `Changed` or `NotFound`.
#[test]
fn the_port_reports_an_exhausted_password_time_as_a_store_error() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    idx.add_user(&HOST, &new_user("fred", T0)).unwrap();
    raw(&f.path)
        .execute(
            "UPDATE users SET password_changed_at_ms = ?1 WHERE name = 'fred'",
            [UnixMs::MAX.as_i64()],
        )
        .unwrap();
    let store = TokenIndex::new(idx);
    let r = ready(UserAdmin::change(
        &store,
        &HOST,
        &UserRef::Name(uname("fred")),
        &UserChange::Password {
            hash: PasswordHash::new(HASH2).unwrap(),
            origin: PasswordOrigin::Chosen,
        },
        at(T0),
    ));
    assert_eq!(r, Err(UserChangeError::Store(AuthStoreError::Unavailable)));
    // Unknown names stay NotFound, not the exhausted error.
    let r = ready(UserAdmin::change(
        &store,
        &HOST,
        &UserRef::Name(uname("nobody")),
        &UserChange::Password {
            hash: PasswordHash::new(HASH2).unwrap(),
            origin: PasswordOrigin::Chosen,
        },
        at(T0),
    ));
    assert_eq!(r, Ok(UserChangeOutcome::NotFound));
}

/// A clock that went backwards: `now` far before the stored value still moves the time
/// strictly forward, so a login that read the old value is refused.
#[test]
fn a_password_change_with_a_clock_behind_still_invalidates_the_verified_time() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("gina", T0)).unwrap();
    idx.change_user(
        &HOST,
        &UserRef::Name(uname("gina")),
        &UserChange::Password {
            hash: PasswordHash::new(HASH2).unwrap(),
            origin: PasswordOrigin::Chosen,
        },
        at(T0 - 1_000_000),
    )
    .unwrap();
    let rec = idx.find_user(u).unwrap().unwrap();
    assert_eq!(rec.password_changed_at.as_i64(), T0 + 1);
    let r = idx
        .insert_session_for_login(&login(u, 1, T0, T0, None), at(T0))
        .unwrap();
    assert_eq!(r, InsertOutcome::UserChanged);
}

// ---- the index's expiry rule equals core's ----

/// For a sweep of `now` around both limits, a session survives `prune_expired_sessions` exactly
/// when core's `SessionRecord::has_ended` says it has not; and the login-path prune agrees.
#[test]
fn prune_keeps_exactly_the_sessions_core_calls_active() {
    let limits = SessionLimits::new(600, 3600).unwrap();
    let idle = 600_000_i64;
    let abs = 3_600_000_i64;
    // (created, last_seen) pairs: idle limit first, absolute limit first, both equal.
    let shapes: [(i64, i64); 3] = [(T0, T0), (T0, T0 + abs - idle + 7), (T0, T0 + abs - idle)];
    for (created, seen) in shapes {
        let rec = SessionRecord {
            digest: dg(1),
            user_id: UserId::new(1).unwrap(),
            created_at: at(created),
            last_seen: at(seen),
            // ADR 0020 section 1: the stored end is the nearer of the two limits.
            expires_at: at((seen + idle).min(created + abs)),
        };
        let first = (seen + idle).min(created + abs);
        for now in [first - 2, first - 1, first, first + 1] {
            for via_login in [false, true] {
                let f = fixture();
                let mut idx = Index::open(&f.path).unwrap();
                let u = idx.add_user(&HOST, &new_user("hal", T0)).unwrap();
                assert_eq!(u.get(), 1);
                raw(&f.path)
                    .execute(
                        "INSERT INTO sessions VALUES (?1, 1, ?2, ?3, ?4)",
                        rusqlite::params![
                            dg(1).as_bytes().as_slice(),
                            created,
                            seen,
                            rec.expires_at.as_i64()
                        ],
                    )
                    .unwrap();
                if via_login {
                    let l = LoginInsert {
                        session: SessionRecord::start(dg(2), u, at(now), &limits).unwrap(),
                        expected_password_changed_at: at(T0),
                        revoke: None,
                    };
                    assert_eq!(
                        idx.insert_session_for_login(&l, at(now)).unwrap(),
                        InsertOutcome::Inserted
                    );
                } else {
                    idx.prune_expired_sessions(at(now)).unwrap();
                }
                let want = !rec.has_ended(at(now));
                assert_eq!(
                    has(&idx, 1),
                    want,
                    "created {created} seen {seen} now {now} login {via_login}"
                );
            }
        }
    }
}

// ---- small contracts ----

/// An empty flush takes no write lock: it returns at once while another connection holds one.
#[test]
fn an_empty_flush_returns_while_another_connection_holds_the_write_lock() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let c = raw(&f.path);
    c.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        let r = idx.flush_sessions_last_seen(&[]);
        tx.send(r.is_ok()).unwrap();
    });
    // Generous hang guard only: the busy timeout is 5 s, so a lock taken would block here.
    let ok = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("an empty flush waited for the write lock");
    assert!(ok);
    c.execute_batch("ROLLBACK").unwrap();
    h.join().unwrap();
}

/// Preferences written through the port read back equal at every range edge, and a write to a
/// missing user is `NotFound` with no row created.
#[test]
fn preferences_at_the_range_edges_round_trip_through_the_ports() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("ivy", T0)).unwrap();
    sign_in(&mut idx, u, 1, T0, T0);
    let store = TokenIndex::new(idx);
    let mut cases = Vec::new();
    for g in [0u8, 1, 2, 8, 16, 32, 64, 255] {
        for s in [0u8, 1, 2, 4, 8, 16, 255] {
            for w in [0u16, 1, 100, 320, 1000, 4000, u16::MAX] {
                for m in [0u16, 1, 10, 60, 1440, u16::MAX] {
                    if let Ok(p) = UiPreferences::new(g, w, w, m, s) {
                        cases.push(p);
                    }
                }
            }
        }
    }
    assert!(cases.len() > 4, "too few valid preference cases");
    for p in cases {
        assert_eq!(
            ready(store.set_preferences(&dg(1), u, &p, at(T0))),
            Ok(ChangeOutcome::Changed)
        );
        let back = ready(UserStore::find(&store, u)).unwrap().unwrap();
        assert_eq!(back.preferences, p);
    }
    let missing = UserId::new(999).unwrap();
    assert_eq!(
        ready(store.set_preferences(&dg(1), missing, &UiPreferences::default(), at(T0))),
        Ok(ChangeOutcome::NotFound)
    );
    assert_eq!(count(&f.path, "SELECT count(*) FROM users"), 1);
}
