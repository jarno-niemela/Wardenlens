//! Changes to users (ticket #923, ADR 0020 sections 2, 4 and 11): who may make them, the last
//! active admin, which logins end, the own password, and all of it against a second connection
//! that commits at the worst moment.

use std::cell::RefCell;
use std::collections::BTreeSet;

use rusqlite::Connection;
use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, UserAdmin,
};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::token_store::TokenId;
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, LastAdmin, OwnPassword, PasswordOrigin, UserChange, UserChangeError, UserChangeOutcome,
    UserRef,
};

use super::auth_tests::ready;
use super::*;
use crate::TokenIndex;
use crate::error::IndexError;
use crate::migrate::MIGRATIONS;

const T0: i64 = 1_700_000_000_000;
const OLD_HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$b2xk";
const NEW_HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$bmV3";
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);
const FORCE: Actor = Actor::CommandLine(LastAdmin::MayGo);

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn dg(b: u8) -> SessionDigest {
    SessionDigest::from_bytes([b; 32])
}

fn session(b: u8) -> Actor {
    Actor::Session(dg(b))
}

fn token() -> Actor {
    Actor::Token(TokenId::parse("aaaaaaaa").unwrap())
}

fn named(name: &str) -> UserRef {
    UserRef::Name(Username::parse(name).unwrap())
}

fn hash(s: &str) -> PasswordHash {
    PasswordHash::new(s).unwrap()
}

fn password(origin: PasswordOrigin) -> UserChange {
    UserChange::Password {
        hash: hash(NEW_HASH),
        origin,
    }
}

fn new_user(name: &str, role: Role, origin: PasswordOrigin) -> NewUser {
    NewUser {
        name: Username::parse(name).unwrap(),
        role,
        password_hash: hash(OLD_HASH),
        password_origin: origin,
        now: at(T0),
    }
}

fn add(idx: &mut Index, name: &str, role: Role) -> UserId {
    idx.add_user(&HOST, &new_user(name, role, PasswordOrigin::Chosen))
        .unwrap()
}

fn record(user: UserId, digest: u8, now: i64) -> SessionRecord {
    let limits = SessionLimits::new(600, 0).unwrap();
    SessionRecord::start(dg(digest), user, at(now), &limits).unwrap()
}

/// Logs the user in at `T0`; the session ends 600 s later.
fn sign_in(idx: &mut Index, user: UserId, digest: u8) {
    let login = LoginInsert {
        session: record(user, digest, T0),
        expected_password_changed_at: get(idx, user).password_changed_at,
        revoke: None,
    };
    let done = idx.insert_session_for_login(&login, at(T0)).unwrap();
    assert_eq!(done, InsertOutcome::Inserted);
}

fn get(idx: &Index, id: UserId) -> UserRecord {
    idx.find_user(id).unwrap().unwrap()
}

fn sessions(idx: &Index) -> BTreeSet<u8> {
    let mut s = idx.conn.prepare("SELECT digest FROM sessions").unwrap();
    s.query_map([], |r| r.get::<_, Vec<u8>>(0).map(|d| d[0]))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Everything a refused change must leave as it was, both generations included.
fn state(idx: &Index) -> String {
    let count = |q: &str| -> i64 { idx.conn.query_row(q, [], |r| r.get(0)).unwrap() };
    let users: Vec<_> = idx
        .list_users()
        .unwrap()
        .into_iter()
        .map(|u| (u.password_hash.expose().to_owned(), u))
        .collect();
    format!(
        "{users:?} {:?} {} {}",
        sessions(idx),
        count("SELECT n FROM auth_generation"),
        count("SELECT generation FROM index_meta")
    )
}

/// The admins `ann` (session 1) and `ada` (session 2) and the viewer `vic` (session 3).
struct World {
    f: Fixture,
    idx: Index,
    ann: UserId,
    ada: UserId,
    vic: UserId,
}

fn world() -> World {
    let (f, mut idx) = open_new();
    let ann = add(&mut idx, "ann", Role::Admin);
    let ada = add(&mut idx, "ada", Role::Admin);
    let vic = add(&mut idx, "vic", Role::Viewer);
    for (user, digest) in [(ann, 1), (ada, 2), (vic, 3)] {
        sign_in(&mut idx, user, digest);
    }
    World {
        f,
        idx,
        ann,
        ada,
        vic,
    }
}

fn every_change() -> Vec<UserChange> {
    vec![
        UserChange::Role(Role::Admin),
        UserChange::Role(Role::Viewer),
        UserChange::Enable,
        UserChange::Disable,
        UserChange::Delete,
        password(PasswordOrigin::Generated),
        password(PasswordOrigin::Chosen),
    ]
}

// ---- the migration ----

#[test]
fn an_index_of_version_9_keeps_its_users_and_logins_and_nobody_must_change() {
    let f = fixture();
    drop(Index::open_with(&f.path, &MIGRATIONS[..9], || {}).unwrap());
    raw(&f.path)
        .execute_batch(
            "INSERT INTO users (id, name, role, password_hash, disabled, created_at_ms, \
             password_changed_at_ms, preferences) VALUES \
             (4, 'ann', 2, '$old', 0, 1700000000000, 1700000000005, '{\"grid_max\":9}'), \
             (6, 'vic', 1, '$vic', 1, 1700000000001, 1700000000001, '{}'); \
             INSERT INTO sessions VALUES (zeroblob(32), 4, 1700000000000, 1700000000000, 1700000600000);",
        )
        .unwrap();
    let mut idx = Index::open(&f.path).unwrap();
    let users = idx.list_users().unwrap();
    assert_eq!(users.len(), 2);
    assert_eq!((users[0].id.get(), users[0].role), (4, Role::Admin));
    assert_eq!(users[0].password_hash.expose(), "$old");
    assert_eq!(users[0].password_changed_at, at(T0 + 5));
    assert_eq!(users[0].preferences.grid_max(), 9);
    assert!(users[1].disabled && !users[0].disabled);
    assert!(users.iter().all(|u| !u.must_change_password));
    assert_eq!(sessions(&idx), BTreeSet::from([0]));
    // The mark works on a migrated user, and going forward again keeps it.
    idx.change_user(
        &HOST,
        &UserRef::Id(users[0].id),
        &password(PasswordOrigin::Generated),
        at(T0),
    )
    .unwrap();
    drop(idx);
    let idx = Index::open(&f.path).unwrap();
    assert!(get(&idx, users[0].id).must_change_password);
}

// ---- who may change users ----

#[test]
fn only_a_live_session_of_an_active_admin_or_the_host_may_change_users() {
    type Setup = fn(&World);
    fn run(w: &World, sql: &str) {
        assert_eq!(w.idx.conn.execute(sql, []).unwrap(), 1, "{sql}");
    }
    let end = T0 + 600_000;
    let rows: [(&str, Actor, i64, Setup, bool); 9] = [
        ("an admin", session(1), T0, |_| {}, true),
        ("the last moment", session(1), end - 1, |_| {}, true),
        ("the end", session(1), end, |_| {}, false),
        ("no such session", session(9), T0, |_| {}, false),
        ("a viewer", session(3), T0, |_| {}, false),
        (
            "disabled meanwhile",
            session(1),
            T0,
            |w| run(w, "UPDATE users SET disabled = 1 WHERE name = 'ann'"),
            false,
        ),
        (
            "demoted meanwhile",
            session(1),
            T0,
            |w| run(w, "UPDATE users SET role = 1 WHERE name = 'ann'"),
            false,
        ),
        ("a token", token(), T0, |_| {}, false),
        ("the host", HOST, T0, |_| {}, true),
    ];
    for (label, actor, now, setup, is_allowed) in rows {
        let refused = |r: Result<(), IndexError>| match r {
            Ok(()) => false,
            Err(IndexError::ActorRefused) => true,
            Err(e) => panic!("{label}: {e:?}"),
        };
        for change in every_change() {
            let mut w = world();
            setup(&w);
            let before = state(&w.idx);
            // By id and by name, and a user that does not exist says nothing to a stranger.
            for user in [UserRef::Id(w.vic), named("vic"), named("ghost")] {
                let done = w.idx.change_user(&actor, &user, &change, at(now));
                assert_eq!(refused(done.map(|_| ())), !is_allowed, "{label} {change:?}");
                if !is_allowed {
                    assert_eq!(state(&w.idx), before, "{label} {change:?}");
                }
            }
        }
        let mut w = world();
        setup(&w);
        let before = state(&w.idx);
        let mut user = new_user("new", Role::Admin, PasswordOrigin::Generated);
        user.now = at(now);
        let done = w.idx.add_user(&actor, &user);
        assert_eq!(refused(done.map(|_| ())), !is_allowed, "{label}: add");
        assert_eq!(state(&w.idx) == before, !is_allowed, "{label}: add");
    }
}

#[test]
fn an_admin_cannot_change_their_own_account_by_id_or_name() {
    for change in every_change() {
        let mut w = world();
        let before = state(&w.idx);
        for user in [UserRef::Id(w.ann), named("ann")] {
            let done = w.idx.change_user(&session(1), &user, &change, at(T0));
            assert!(matches!(done, Err(IndexError::OwnAccount)), "{done:?}");
        }
        assert_eq!(state(&w.idx), before, "{change:?}");
    }
}

#[test]
fn a_user_is_found_by_id_or_name_and_an_unknown_one_changes_nothing() {
    for change in every_change() {
        let mut w = world();
        let before = state(&w.idx);
        for user in [UserRef::Id(UserId::new(99).unwrap()), named("ghost")] {
            let done = w.idx.change_user(&HOST, &user, &change, at(T0)).unwrap();
            assert_eq!(done, UserChangeOutcome::NotFound);
        }
        assert_eq!(state(&w.idx), before, "{change:?}");
    }
    let mut w = world();
    for (user, id) in [(UserRef::Id(w.vic), w.vic), (named("ada"), w.ada)] {
        w.idx
            .change_user(&HOST, &user, &UserChange::Disable, at(T0))
            .unwrap();
        assert!(get(&w.idx, id).disabled);
    }
    assert!(!get(&w.idx, w.ann).disabled);
}

// ---- the last active admin ----

/// Every change to every kind of user, with zero, one and two active admins. The rule is written
/// down here a second time, on the list of users before and after.
#[test]
fn only_the_change_that_takes_away_the_last_active_admin_is_refused() {
    // (role, disabled) of the user that is changed; how many other active admins there are.
    let targets = [
        (Role::Admin, false),
        (Role::Admin, true),
        (Role::Viewer, false),
        (Role::Viewer, true),
    ];
    let mut refusals = 0;
    for (role, is_disabled) in targets {
        for others in 0..=1 {
            for change in every_change() {
                let (_f, mut idx) = open_new();
                let id = add(&mut idx, "target", role);
                if is_disabled {
                    idx.change_user(&FORCE, &UserRef::Id(id), &UserChange::Disable, at(T0))
                        .unwrap();
                }
                for _ in 0..others {
                    add(&mut idx, "other", Role::Admin);
                }
                // A disabled admin is no way in, so it does not count.
                let gone = add(&mut idx, "gone", Role::Admin);
                idx.change_user(&FORCE, &UserRef::Id(gone), &UserChange::Disable, at(T0))
                    .unwrap();
                let was_admin = role == Role::Admin && !is_disabled;
                let takes = matches!(
                    change,
                    UserChange::Role(Role::Viewer) | UserChange::Disable | UserChange::Delete
                );
                let is_refused = was_admin && takes && others == 0;
                let label = format!("{role} disabled={is_disabled} others={others} {change:?}");

                let before = state(&idx);
                let done = idx.change_user(&HOST, &UserRef::Id(id), &change, at(T0));
                if is_refused {
                    refusals += 1;
                    assert!(matches!(done, Err(IndexError::LastAdmin)), "{label}");
                    assert_eq!(state(&idx), before, "{label}");
                    let done = idx.change_user(&FORCE, &UserRef::Id(id), &change, at(T0));
                    assert_eq!(done.unwrap(), UserChangeOutcome::Changed, "{label}");
                } else {
                    assert!(done.is_ok(), "{label}: {done:?}");
                }
            }
        }
    }
    assert_eq!(refusals, 3);
}

#[test]
fn a_user_can_be_added_when_there_is_no_active_admin() {
    let (_f, mut idx) = open_new();
    add(&mut idx, "vic", Role::Viewer);
    let ann = add(&mut idx, "ann", Role::Admin);
    idx.change_user(&FORCE, &UserRef::Id(ann), &UserChange::Disable, at(T0))
        .unwrap();
    add(&mut idx, "second", Role::Viewer);
    // And the ways back in.
    let enabled = idx.change_user(&HOST, &UserRef::Id(ann), &UserChange::Enable, at(T0));
    assert_eq!(enabled.unwrap(), UserChangeOutcome::Changed);
    assert!(!get(&idx, ann).disabled);
}

// ---- which logins end ----

#[test]
fn a_change_ends_the_logins_of_that_user_as_adr_0020_says_and_of_nobody_else() {
    // (change to vic, a viewer; disabled before; the outcome; do the logins end)
    use UserChangeOutcome::{Changed, Same};
    let rows = [
        (UserChange::Role(Role::Admin), false, Changed, true),
        (UserChange::Role(Role::Viewer), false, Same, false),
        (UserChange::Disable, false, Changed, true),
        (UserChange::Disable, true, Changed, true),
        (UserChange::Enable, true, Changed, false),
        (UserChange::Enable, false, Same, false),
        (UserChange::Delete, false, Changed, true),
        (password(PasswordOrigin::Chosen), false, Changed, true),
        (password(PasswordOrigin::Generated), false, Changed, true),
        (password(PasswordOrigin::Chosen), true, Changed, true),
    ];
    for (change, is_disabled, outcome, ends) in rows {
        let mut w = world();
        sign_in(&mut w.idx, w.vic, 4);
        // Set directly, so that the logins of a disabled user are still there to be ended.
        w.idx
            .conn
            .execute(
                "UPDATE users SET disabled = ?1 WHERE name = 'vic'",
                [is_disabled],
            )
            .unwrap();
        // The delete has to end them itself.
        w.idx
            .conn
            .execute_batch("PRAGMA foreign_keys = OFF")
            .unwrap();
        let before = state(&w.idx);
        let done = w
            .idx
            .change_user(&session(1), &named("vic"), &change, at(T0));
        assert_eq!(done.unwrap(), outcome, "{change:?}");
        let left = if ends {
            BTreeSet::from([1, 2])
        } else {
            BTreeSet::from([1, 2, 3, 4])
        };
        assert_eq!(sessions(&w.idx), left, "{change:?}");
        assert_eq!(state(&w.idx) == before, outcome == Same, "{change:?}");
    }
}

#[test]
fn each_change_writes_its_own_columns_only() {
    let columns = |idx: &Index, id| {
        let u = get(idx, id);
        let hash = u.password_hash.expose().to_owned();
        let changed = u.password_changed_at.as_i64() - T0;
        (u.role, u.disabled, hash, changed, u.must_change_password)
    };
    let mut w = world();
    let vic = w.vic;
    let old = OLD_HASH.to_owned();
    let new = NEW_HASH.to_owned();
    let steps = [
        (
            UserChange::Role(Role::Admin),
            (Role::Admin, false, old.clone(), 0, false),
        ),
        (
            UserChange::Disable,
            (Role::Admin, true, old.clone(), 0, false),
        ),
        // A new password does not enable, and moves its time although the clock stands.
        (
            password(PasswordOrigin::Generated),
            (Role::Admin, true, new.clone(), 1, true),
        ),
        (
            UserChange::Enable,
            (Role::Admin, false, new.clone(), 1, true),
        ),
        (
            UserChange::Role(Role::Viewer),
            (Role::Viewer, false, new.clone(), 1, true),
        ),
        (
            password(PasswordOrigin::Chosen),
            (Role::Viewer, false, new, 2, false),
        ),
    ];
    for (change, want) in steps {
        w.idx
            .change_user(&HOST, &UserRef::Id(vic), &change, at(T0))
            .unwrap();
        assert_eq!(columns(&w.idx, vic), want, "{change:?}");
    }
    assert_eq!(
        columns(&w.idx, w.ada),
        (Role::Admin, false, old, 0, false),
        "another user"
    );
}

#[test]
fn a_new_user_with_a_generated_password_must_change_it() {
    let (_f, mut idx) = open_new();
    for (name, origin, must) in [
        ("typed", PasswordOrigin::Chosen, false),
        ("made", PasswordOrigin::Generated, true),
    ] {
        let id = idx
            .add_user(&HOST, &new_user(name, Role::Viewer, origin))
            .unwrap();
        assert_eq!(get(&idx, id).must_change_password, must, "{name}");
    }
}

// ---- the own password ----

fn own(user: UserId, expected: i64) -> OwnPassword {
    OwnPassword {
        hash: hash(NEW_HASH),
        expected_password_changed_at: at(expected),
        session: record(user, 50, T0 + 10),
    }
}

#[test]
fn an_own_password_clears_the_mark_and_leaves_only_the_new_session() {
    let mut w = world();
    w.idx
        .conn
        .execute_batch("UPDATE users SET must_change_password = 1")
        .unwrap();
    sign_in(&mut w.idx, w.vic, 4);
    let done = w
        .idx
        .change_own_password(&dg(3), &own(w.vic, T0), at(T0 + 10));
    assert_eq!(done.unwrap(), InsertOutcome::Inserted);
    let vic = get(&w.idx, w.vic);
    assert_eq!(vic.password_hash.expose(), NEW_HASH);
    assert_eq!(vic.password_changed_at, at(T0 + 10));
    assert!(!vic.must_change_password);
    assert_eq!(sessions(&w.idx), BTreeSet::from([1, 2, 50]));
    let made = w.idx.find_session(&dg(50)).unwrap().unwrap();
    assert_eq!(made.user_id, w.vic);
    assert_eq!(made.created_at, at(T0 + 10));
    assert_eq!(made.expires_at, at(T0 + 600_010));
    // Nobody else's password or mark.
    let ann = get(&w.idx, w.ann);
    assert_eq!(ann.password_hash.expose(), OLD_HASH);
    assert!(ann.must_change_password);
}

#[test]
fn an_own_password_needs_the_live_session_of_that_active_user_and_the_known_time() {
    let end = T0 + 600_000;
    let disable = "UPDATE users SET disabled = 1 WHERE name = 'vic'";
    let rows = [
        ("another user's session", 1, T0, T0, ""),
        ("no session", 9, T0, T0, ""),
        ("ended", 3, T0, end, ""),
        ("disabled", 3, T0, T0, disable),
        ("changed since", 3, T0 - 1, T0, ""),
        ("a later time", 3, T0 + 1, T0, ""),
    ];
    for (label, digest, expected, now, sql) in rows {
        let mut w = world();
        w.idx.conn.execute_batch(sql).unwrap();
        let before = state(&w.idx);
        let done = w
            .idx
            .change_own_password(&dg(digest), &own(w.vic, expected), at(now));
        assert_eq!(done.unwrap(), InsertOutcome::UserChanged, "{label}");
        assert_eq!(state(&w.idx), before, "{label}");
    }
}

/// The order that matters: the user's request reads the time and hashes, the admin's reset lands,
/// the user's write comes last.
#[test]
fn an_own_password_that_was_still_hashing_does_not_undo_a_reset() {
    let mut w = world();
    let known = get(&w.idx, w.vic).password_changed_at.as_i64();
    let reset = UserChange::Password {
        hash: hash("$reset"),
        origin: PasswordOrigin::Generated,
    };
    w.idx
        .change_user(&session(1), &UserRef::Id(w.vic), &reset, at(T0))
        .unwrap();
    // Even with a session: here one that began with the generated password.
    sign_in(&mut w.idx, w.vic, 3);
    let done = w
        .idx
        .change_own_password(&dg(3), &own(w.vic, known), at(T0));
    assert_eq!(done.unwrap(), InsertOutcome::UserChanged);
    let vic = get(&w.idx, w.vic);
    assert_eq!(vic.password_hash.expose(), "$reset");
    assert!(vic.must_change_password);
}

#[test]
fn an_own_password_that_cannot_be_stored_leaves_the_old_logins() {
    let mut w = world();
    // The digest of the new session is taken by another user.
    sign_in(&mut w.idx, w.ada, 50);
    let before = state(&w.idx);
    let done = w.idx.change_own_password(&dg(3), &own(w.vic, T0), at(T0));
    let op = "set own password";
    assert!(
        matches!(done, Err(IndexError::Constraint { op: o }) if o == op),
        "{done:?}"
    );
    assert_eq!(state(&w.idx), before);
}

/// A copied cookie must not live on, so the id of the page's old session cannot be used again.
#[test]
fn an_own_password_needs_a_session_with_a_fresh_id() {
    let mut w = world();
    let before = state(&w.idx);
    let mut again = own(w.vic, T0);
    again.session.digest = dg(3);
    let done = w.idx.change_own_password(&dg(3), &again, at(T0));
    assert!(
        matches!(done, Err(IndexError::Constraint { .. })),
        "{done:?}"
    );
    assert_eq!(state(&w.idx), before);
}

// ---- the own preferences ----

#[test]
fn preferences_need_the_live_session_of_that_active_user() {
    let prefs = UiPreferences::new(12, 200, 100, 30, 4).unwrap();
    let end = T0 + 600_000;
    for (label, digest, now, is_disabled, is_ok) in [
        ("own", 3, end - 1, false, true),
        ("an admin's", 1, T0, false, false),
        ("none", 9, T0, false, false),
        ("ended", 3, end, false, false),
        ("disabled", 3, T0, true, false),
    ] {
        let mut w = world();
        w.idx
            .conn
            .execute(
                "UPDATE users SET disabled = ?1 WHERE name = 'vic'",
                [is_disabled],
            )
            .unwrap();
        let before = state(&w.idx);
        let done = w
            .idx
            .set_user_preferences(&dg(digest), w.vic, &prefs, at(now))
            .unwrap();
        assert_eq!(done == ChangeOutcome::Changed, is_ok, "{label}");
        assert_eq!(get(&w.idx, w.vic).preferences == prefs, is_ok, "{label}");
        assert_eq!(state(&w.idx) == before, !is_ok, "{label}");
    }
}

// ---- two connections at once ----

thread_local! {
    /// The other connection, inside a write transaction that it has not committed yet.
    static OTHER: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

/// SQLite calls this when the write lock is taken: the moment at which the index waits. Now the
/// other connection commits.
fn commit_other(_: i32) -> bool {
    OTHER.with_borrow_mut(|c| c.take().is_some_and(|c| c.execute_batch("COMMIT").is_ok()))
}

/// Runs `f` while another connection has made `sql` but commits it only when `f` waits for the
/// lock. Whatever `f` reads before it has the lock is the old state.
fn against<R>(w: &mut World, sql: &str, f: impl FnOnce(&mut Index) -> R) -> R {
    let other = raw(&w.f.path);
    other
        .execute_batch(&format!("PRAGMA foreign_keys = ON; BEGIN IMMEDIATE; {sql}"))
        .unwrap();
    OTHER.set(Some(other));
    w.idx.conn.busy_handler(Some(commit_other)).unwrap();
    let out = f(&mut w.idx);
    assert!(OTHER.take().is_none(), "the change never waited");
    out
}

#[test]
fn of_two_changes_at_once_the_second_does_not_take_the_last_admin() {
    for first in [
        "UPDATE users SET disabled = 1 WHERE name = 'ada'",
        "UPDATE users SET role = 1 WHERE name = 'ada'",
        "DELETE FROM users WHERE name = 'ada'",
    ] {
        for change in [
            UserChange::Role(Role::Viewer),
            UserChange::Disable,
            UserChange::Delete,
        ] {
            let mut w = world();
            let ann = UserRef::Id(w.ann);
            let done = against(&mut w, first, |i| {
                i.change_user(&HOST, &ann, &change, at(T0))
            });
            assert!(matches!(done, Err(IndexError::LastAdmin)), "{done:?}");
            let left = get(&w.idx, w.ann);
            assert!(!left.disabled && left.role == Role::Admin);
        }
    }
}

#[test]
fn of_two_admins_who_disable_each_other_the_second_is_refused() {
    // What the change of ada by the first one writes.
    let first = "DELETE FROM sessions WHERE user_id = (SELECT id FROM users WHERE name = 'ada'); \
                 UPDATE users SET disabled = 1 WHERE name = 'ada';";
    let mut w = world();
    let ann = UserRef::Id(w.ann);
    let done = against(&mut w, first, |i| {
        i.change_user(&session(2), &ann, &UserChange::Disable, at(T0))
    });
    assert!(matches!(done, Err(IndexError::ActorRefused)), "{done:?}");
    assert!(!get(&w.idx, w.ann).disabled);
}

#[test]
fn a_logout_or_reset_that_commits_first_stops_every_write_of_that_session() {
    let mut w = world();
    let user = new_user("new", Role::Admin, PasswordOrigin::Generated);
    let done = against(&mut w, "DELETE FROM sessions", |i| {
        i.add_user(&session(1), &user)
    });
    assert!(matches!(done, Err(IndexError::ActorRefused)), "{done:?}");
    assert_eq!(w.idx.list_users().unwrap().len(), 3);

    let mut w = world();
    let vic = w.vic;
    let done = against(&mut w, "DELETE FROM sessions", |i| {
        i.set_user_preferences(&dg(3), vic, &UiPreferences::default(), at(T0))
    });
    assert_eq!(done.unwrap(), ChangeOutcome::NotFound);

    // The session is left on purpose: the time alone has to stop it.
    let mut w = world();
    let reset = "UPDATE users SET password_hash = '$reset', \
                 password_changed_at_ms = password_changed_at_ms + 1 WHERE name = 'vic'";
    let done = against(&mut w, reset, |i| {
        i.change_own_password(&dg(3), &own(vic, T0), at(T0))
    });
    assert_eq!(done.unwrap(), InsertOutcome::UserChanged);
    assert_eq!(get(&w.idx, vic).password_hash.expose(), "$reset");
}

// ---- the port ----

#[test]
fn the_port_names_each_refusal_and_passes_every_argument_on() {
    let mut w = world();
    let (ann, ada, vic) = (w.ann, w.ada, w.vic);
    w.idx
        .change_user(&HOST, &UserRef::Id(ada), &UserChange::Delete, at(T0))
        .unwrap();
    let store = TokenIndex::new(w.idx);
    let user = new_user("new", Role::Viewer, PasswordOrigin::Generated);
    assert_eq!(
        ready(store.add(&token(), &user)),
        Err(AddUserError::ActorRefused)
    );
    assert!(ready(store.add(&session(1), &user)).is_ok());
    let change = |actor: &Actor, id, change: &UserChange| {
        ready(store.change(actor, &UserRef::Id(id), change, at(T0)))
    };
    let disable = UserChange::Disable;
    assert_eq!(
        change(&session(3), vic, &disable),
        Err(UserChangeError::ActorRefused)
    );
    assert_eq!(
        change(&session(1), ann, &disable),
        Err(UserChangeError::OwnAccount)
    );
    assert_eq!(
        change(&HOST, ann, &disable),
        Err(UserChangeError::LastAdmin)
    );
    assert_eq!(
        ready(store.change_own_password(&dg(3), &own(vic, T0), at(T0))),
        Ok(InsertOutcome::Inserted)
    );
    assert_eq!(
        change(&session(1), vic, &disable),
        Ok(UserChangeOutcome::Changed)
    );
    let busy = crate::user_change_error(&IndexError::Busy { op: "x" });
    assert_eq!(busy, UserChangeError::Store(AuthStoreError::Busy));
}

// ---- the count of logins (#879) ----

#[test]
fn the_count_of_logins_has_each_user_with_a_session_that_has_not_ended() {
    let mut w = world();
    let first = w.idx.count_active_sessions(at(T0)).unwrap();
    let all: u32 = first.iter().map(|(_, n)| n).sum();
    assert_eq!(usize::try_from(all).unwrap(), sessions(&w.idx).len());
    sign_in(&mut w.idx, w.vic, 77);
    let of_vic = |list: &[(UserId, u32)]| list.iter().find(|(id, _)| *id == w.vic).map(|(_, n)| *n);
    let second = w.idx.count_active_sessions(at(T0)).unwrap();
    assert_eq!(
        of_vic(&second),
        Some(of_vic(&first).unwrap_or(0).saturating_add(1))
    );
    // The end itself is over, as everywhere.
    let end = T0 + 600_000;
    assert_eq!(w.idx.count_active_sessions(at(end - 1)).unwrap(), second);
    assert_eq!(w.idx.count_active_sessions(at(end)).unwrap(), []);
}
