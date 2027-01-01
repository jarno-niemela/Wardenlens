//! Adversarial tests for #291 (PR #436): the users, sessions and token-role tables of ADR 0009
//! section 2.7. Synthetic data on temp databases only.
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
use std::sync::{Arc, Barrier};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rusqlite::Connection;
use wardenlens_core::auth_store::{AddUserError, NewUser, UserAdmin, UserStore};
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, MAX_SESSIONS_PER_USER, SessionDigest, SessionLimits, SessionRecord,
    SessionUse,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{MAX_USERS, PasswordHash, Role, UserId, Username};
use wardenlens_core::user_change::{Actor, LastAdmin, PasswordOrigin, UserChange, UserRef};
use wardenlens_index::{Index, IndexError, TokenIndex};

/// The command line without `--force`.
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);

const T0: i64 = 1_700_000_000_000;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";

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
    let mut d = [0xA5u8; 32];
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

fn sign_in(idx: &mut Index, user: UserId, digest: u16, now: i64, pca: i64, revoke: Option<u16>) {
    let r = idx
        .insert_session_for_login(&login(user, digest, now, pca, revoke), at(now))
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

fn count(p: &Path, sql: &str) -> i64 {
    raw(p).query_row(sql, [], |r| r.get(0)).unwrap()
}

// ---- round trip at the edge of the time range ----

/// `set_password` stores `max(now, old + 1)`. A user whose `password_changed_at` is the last
/// representable instant gets a value past `UnixMs::MAX`, which the store's own reader then
/// refuses: one port write makes every `list()` (the snapshot) fail.
#[test]
fn set_password_never_writes_a_time_its_own_reader_refuses() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let max = UnixMs::MAX.as_i64();
    let id = idx.add_user(&HOST, &new_user("edge", max)).unwrap();
    idx.add_user(&HOST, &new_user("bystander", T0)).unwrap();
    // Refusing the change is acceptable; writing an unreadable row is not.
    let _ = idx.change_user(
        &HOST,
        &UserRef::Name(uname("edge")),
        &UserChange::Password {
            hash: PasswordHash::new(HASH).unwrap(),
            origin: PasswordOrigin::Chosen,
        },
        UnixMs::MAX,
    );
    assert!(
        idx.find_user(id).is_ok(),
        "the edited row no longer reads back: {:?}",
        idx.find_user(id).err()
    );
    assert!(
        idx.list_users().is_ok(),
        "one user's password change broke the listing of every user: {:?}",
        idx.list_users().err()
    );
}

// ---- eviction order ----

/// A logout of the newest session frees a rowid that the next insert reuses; the per-user
/// eviction must still remove the oldest live session, never a newer one.
#[test]
fn eviction_after_logging_out_the_newest_still_removes_the_oldest() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
    let per = MAX_SESSIONS_PER_USER as u16;
    for d in 1..=per {
        sign_in(&mut idx, u, d, T0 + i64::from(d), T0, None);
    }
    assert!(idx.delete_session(&dg(per)).unwrap());
    sign_in(&mut idx, u, 100, T0 + 100, T0, None);
    sign_in(&mut idx, u, 101, T0 + 101, T0, None);
    assert!(!has(&idx, 1), "the oldest survived");
    for d in 2..per {
        assert!(has(&idx, d), "a newer session {d} was evicted");
    }
    assert!(has(&idx, 100) && has(&idx, 101));
}

/// A login at the per-user cap that presents one of the user's own sessions: the revoke frees the
/// slot, so no other session of that user is evicted.
#[test]
fn a_login_at_the_cap_presenting_an_own_session_evicts_nothing_else() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
    let per = MAX_SESSIONS_PER_USER as u16;
    for d in 1..=per {
        sign_in(&mut idx, u, d, T0 + i64::from(d), T0, None);
    }
    sign_in(&mut idx, u, 50, T0 + 50, T0, Some(5));
    assert!(!has(&idx, 5));
    for d in (1..=per).filter(|d| *d != 5) {
        assert!(
            has(&idx, d),
            "session {d} evicted although the revoke freed a slot"
        );
    }
    assert!(has(&idx, 50));
}

/// An expired session of the user is pruned before the per-user eviction, so a live one is kept.
#[test]
fn the_prune_runs_before_the_eviction_so_no_live_session_is_lost() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
    let per = MAX_SESSIONS_PER_USER as u16;
    let idle = i64::try_from(SessionLimits::DEFAULT.idle().as_millis()).unwrap();
    for d in 1..=per {
        sign_in(&mut idx, u, d, T0 + i64::from(d), T0, None);
    }
    // Keep sessions 1..per alive except the newest (per), which goes idle. The use comes before
    // the first of them ends: an ended session stays ended (ADR 0020 section 1).
    let used = T0 + idle;
    let seen: Vec<_> = (1..per)
        .map(|d| SessionUse {
            digest: dg(d),
            at: at(used),
            ends_at: at(used + idle),
        })
        .collect();
    idx.flush_sessions_last_seen(&seen).unwrap();
    sign_in(&mut idx, u, 77, used + i64::from(per), T0, None);
    assert!(!has(&idx, per), "the idle session was not pruned");
    for d in 1..per {
        assert!(
            has(&idx, d),
            "live session {d} evicted while an expired one was pruned"
        );
    }
}

/// With every user at the per-user cap and the total at its cap, a ninth login of one user evicts
/// that user's oldest, never another user's session.
#[test]
fn a_full_store_evicts_only_the_logging_in_users_oldest() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let per = MAX_SESSIONS_PER_USER as u16;
    let mut users = Vec::new();
    for i in 0..MAX_USERS {
        users.push(
            idx.add_user(&HOST, &new_user(&format!("u{i}"), T0))
                .unwrap(),
        );
    }
    let mut d = 1u16;
    for u in &users {
        for _ in 0..per {
            sign_in(&mut idx, *u, d, T0 + i64::from(d), T0, None);
            d += 1;
        }
    }
    assert_eq!(count(&f.path, "SELECT count(*) FROM sessions"), 512);
    // The last user logs in again: their oldest goes, user 0's oldest (digest 1) stays.
    let last = *users.last().unwrap();
    let last_first = d - per;
    sign_in(&mut idx, last, 9000, T0 + 9000, T0, None);
    assert!(has(&idx, 1), "another user's session was evicted");
    assert!(!has(&idx, last_first));
    assert_eq!(count(&f.path, "SELECT count(*) FROM sessions"), 512);
}

// ---- concurrency and atomicity ----

/// Many threads add users through one shared adapter: exactly `MAX_USERS` succeed, the rest are
/// `Full` or `NameTaken`, and no name is stored twice.
#[test]
fn concurrent_adds_respect_the_cap_and_the_unique_name() {
    let f = fixture();
    let store = Arc::new(TokenIndex::new(Index::open(&f.path).unwrap()));
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let mut hs = Vec::new();
    for t in 0..threads {
        let s = Arc::clone(&store);
        let b = Arc::clone(&barrier);
        hs.push(std::thread::spawn(move || {
            b.wait();
            let mut ok = 0;
            for i in 0..20 {
                // Half the names collide across threads.
                let name = if i % 2 == 0 {
                    format!("shared{i}")
                } else {
                    format!("t{t}x{i}")
                };
                match ready(s.add(&HOST, &new_user(&name, T0))) {
                    Ok(_) => ok += 1,
                    Err(AddUserError::Full | AddUserError::NameTaken) => {}
                    Err(e) => panic!("unexpected {e:?}"),
                }
            }
            ok
        }));
    }
    let total: usize = hs.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(total, MAX_USERS);
    let list = ready(UserStore::list(&*store)).unwrap();
    assert_eq!(list.len(), MAX_USERS);
    let mut names: Vec<_> = list.iter().map(|u| u.name.as_str().to_owned()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), MAX_USERS);
}

/// A login insert that meets a held write lock is `Busy` and writes nothing at all: no session,
/// no prune, no revoke, no generation bump.
#[test]
fn a_busy_login_insert_writes_nothing() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
    sign_in(&mut idx, u, 1, T0, T0, None);
    let gen_before = count(&f.path, "SELECT n FROM auth_generation");
    let holder = raw(&f.path);
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let r = idx
        .with_busy_timeout(Duration::from_millis(50), |i| {
            i.insert_session_for_login(&login(u, 2, T0 + 10, T0, Some(1)), at(T0 + 10))
        })
        .unwrap();
    assert!(matches!(r, Err(IndexError::Busy { .. })), "{r:?}");
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    assert!(
        has(&idx, 1),
        "the presented session was revoked by a failed login"
    );
    assert!(!has(&idx, 2));
    assert_eq!(count(&f.path, "SELECT n FROM auth_generation"), gen_before);
}

/// A duplicate digest in the login insert is an error, and the presented session it named is not
/// revoked (the whole transaction rolls back).
#[test]
fn a_duplicate_digest_login_rolls_back_the_revoke() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let alice = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
    let bob = idx.add_user(&HOST, &new_user("bob", T0)).unwrap();
    sign_in(&mut idx, alice, 1, T0, T0, None);
    sign_in(&mut idx, bob, 2, T0, T0, None);
    let r = idx.insert_session_for_login(&login(alice, 2, T0 + 5, T0, Some(1)), at(T0 + 5));
    assert!(r.is_err(), "{r:?}");
    assert!(has(&idx, 1), "revoke survived a failed insert");
    let s = idx.find_session(&dg(2)).unwrap().unwrap();
    assert_eq!(s.user_id, bob, "bob's session was taken over");
}

// ---- triggers ----

/// The auth generation moves when a disable or delete ends sessions through the cascade (raw
/// delete with foreign keys on), so a second handle sees the sessions go.
#[test]
fn a_cascaded_session_delete_moves_the_generation() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
    sign_in(&mut idx, u, 1, T0, T0, None);
    drop(idx);
    let c = raw(&f.path);
    c.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    let before: i64 = c
        .query_row("SELECT n FROM auth_generation", [], |r| r.get(0))
        .unwrap();
    c.execute("DELETE FROM users WHERE name = 'alice'", [])
        .unwrap();
    let after: i64 = c
        .query_row("SELECT n FROM auth_generation", [], |r| r.get(0))
        .unwrap();
    assert!(
        after >= before + 2,
        "user delete + session cascade: {before} -> {after}"
    );
    let left: i64 = c
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

/// A token touch (`last_used_at_ms`) never moves the auth generation; a revoke does.
#[test]
fn a_token_touch_does_not_move_the_auth_generation_but_a_revoke_does() {
    use wardenlens_core::token_store::{NewToken, TokenId, TokenName};
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let id = TokenId::parse("abcdefgh").unwrap();
    idx.insert_token(&NewToken {
        id,
        digest: [3; 32],
        name: TokenName::new("t").unwrap(),
        created_at: at(T0),
        role: Role::Admin,
    })
    .unwrap();
    let g0 = count(&f.path, "SELECT n FROM auth_generation");
    assert!(idx.touch_token(&id, at(T0 + 10_000_000)).unwrap());
    assert_eq!(count(&f.path, "SELECT n FROM auth_generation"), g0);
    idx.revoke_token(&id).unwrap();
    assert!(count(&f.path, "SELECT n FROM auth_generation") > g0);
    let list = idx.list_tokens().unwrap();
    assert_eq!(list[0].role, Role::Admin);
}

// ---- migration ----

/// A stray object named like a new table makes migration 6 fail: typed error, version 5 kept, the
/// token table keeps its old shape (no half-added role column) and the old rows.
#[test]
fn a_failing_migration_6_leaves_version_5_and_no_role_column() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    {
        let c = raw(&f.path);
        c.execute_batch(
            "DROP TABLE sessions; DROP TABLE users; DROP TABLE auth_keys; \
             DROP TABLE auth_generation; \
             DROP TRIGGER tokens_auth_ins; DROP TRIGGER tokens_auth_del; \
             DROP TRIGGER tokens_auth_upd; ALTER TABLE api_tokens DROP COLUMN role; \
             ALTER TABLE cameras DROP COLUMN motion_detect; ALTER TABLE cameras DROP COLUMN motion_method; ALTER TABLE cameras DROP COLUMN motion_sensitivity; ALTER TABLE cameras DROP COLUMN motion_device; \
             DROP TABLE motion_masks; ALTER TABLE cameras DROP COLUMN registration; DROP TABLE event_recovery; DROP INDEX events_filtered; DROP INDEX events_pending; \
             ALTER TABLE events DROP COLUMN filter_reason; ALTER TABLE events DROP COLUMN verdict; \
             PRAGMA user_version = 5; \
             INSERT INTO api_tokens (id, digest, name, created_at_ms) \
             VALUES ('aaaaaaaa', zeroblob(32), 'one', 1700000000000);",
        )
        .unwrap();
    }
    let before = std::fs::read(&f.path).unwrap();
    // A clean v5 migrates and keeps the token as a viewer.
    let copy = f.path.with_file_name("291-copy.db");
    std::fs::copy(&f.path, &copy).unwrap();
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600)).unwrap();
    {
        let idx = Index::open(&copy).unwrap();
        let t = idx.list_tokens().unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].role, Role::Viewer);
    }
    assert_eq!(std::fs::read(&f.path).unwrap(), before);
    // A stray `users` table in the v5 file: the open fails typed, the file stays as it was.
    raw(&f.path)
        .execute_batch("CREATE TABLE users (x INTEGER);")
        .unwrap();
    let before = std::fs::read(&f.path).unwrap();
    let err = Index::open(&f.path).unwrap_err();
    assert!(
        !matches!(err, IndexError::Busy { .. }),
        "unexpected busy: {err:?}"
    );
    assert_eq!(std::fs::read(&f.path).unwrap(), before, "{err:?}");
    assert_eq!(count(&f.path, "PRAGMA user_version"), 5);
    let cols = count(
        &f.path,
        "SELECT count(*) FROM pragma_table_info('api_tokens') WHERE name = 'role'",
    );
    assert_eq!(cols, 0, "half-added role column");
}

/// The read-only handle accepts a version 6 file with users and sessions in it.
#[test]
fn the_read_only_handle_opens_a_version_6_file_with_auth_rows() {
    let f = fixture();
    {
        let mut idx = Index::open(&f.path).unwrap();
        let u = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
        sign_in(&mut idx, u, 1, T0, T0, None);
    }
    let ro = Index::open_read_only(&f.path);
    assert!(ro.is_ok(), "{:?}", ro.err());
}

/// A password change of a disabled user keeps it disabled, and a login with the new timestamp is
/// still refused.
#[test]
fn a_password_change_does_not_re_enable_a_disabled_user() {
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let u = idx.add_user(&HOST, &new_user("alice", T0)).unwrap();
    idx.change_user(
        &HOST,
        &UserRef::Name(uname("alice")),
        &UserChange::Disable,
        at(T0),
    )
    .unwrap();
    idx.change_user(
        &HOST,
        &UserRef::Name(uname("alice")),
        &UserChange::Password {
            hash: PasswordHash::new(HASH).unwrap(),
            origin: PasswordOrigin::Chosen,
        },
        at(T0 + 5),
    )
    .unwrap();
    let rec = idx.find_user(u).unwrap().unwrap();
    assert!(rec.disabled);
    let pca = rec.password_changed_at.as_i64();
    let r = idx
        .insert_session_for_login(&login(u, 1, T0 + 6, pca, None), at(T0 + 6))
        .unwrap();
    assert_eq!(r, InsertOutcome::UserChanged);
    assert!(!has(&idx, 1));
}
