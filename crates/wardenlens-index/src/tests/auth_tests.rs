//! Users, sessions and the token role (ticket #291, ADR 0009 section 2.7): the migration, every
//! port method on a temp database, every `CHECK` at its boundary, the expiry boundary, the query
//! plans and the schema assertion that no column holds a plaintext session id or password.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, CorruptRow, NewUser, SessionStore, UserAdmin,
    UserStore,
};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, MAX_SESSIONS, MAX_SESSIONS_PER_USER, SessionDigest, SessionLimits,
    SessionRecord, SessionUse,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::token_store::{NewToken, TokenAdmin, TokenId, TokenName, TokenStore};
use wardenlens_core::user::{MAX_USERS, PasswordHash, Role, UserId, Username};

use super::*;
use crate::TokenIndex;
use crate::error::IndexError;
use crate::migrate::MIGRATIONS;
use crate::sql;
use wardenlens_core::user_change::{
    Actor, LastAdmin, PasswordOrigin, UserChange, UserChangeOutcome, UserRef,
};

/// The command line with `--force`: these tests are not about the last admin.
const HOST: Actor = Actor::CommandLine(LastAdmin::MayGo);

const T0: i64 = 1_700_000_000_000;
const HASH: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2g";

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn uname(s: &str) -> Username {
    Username::parse(s).unwrap()
}

fn phc(s: &str) -> PasswordHash {
    PasswordHash::new(s).unwrap()
}

fn new_user(name: &str, role: Role, now: i64) -> NewUser {
    NewUser {
        name: uname(name),
        role,
        password_hash: phc(HASH),
        now: at(now),
        password_origin: PasswordOrigin::Chosen,
    }
}

fn dg(b: u8) -> SessionDigest {
    SessionDigest::from_bytes([b; 32])
}

/// 12 h and 7 days: the former defaults, now as explicit values.
fn limits() -> SessionLimits {
    SessionLimits::new(43_200, 604_800).unwrap()
}

fn idle_ms() -> i64 {
    i64::try_from(limits().idle().as_millis()).unwrap()
}

fn abs_ms() -> i64 {
    i64::try_from(limits().absolute().unwrap().as_millis()).unwrap()
}

fn login(user: UserId, digest: u8, now: i64, pca: i64, revoke: Option<u8>) -> LoginInsert {
    LoginInsert {
        session: SessionRecord::start(dg(digest), user, at(now), &limits()).unwrap(),
        expected_password_changed_at: at(pca),
        revoke: revoke.map(dg),
    }
}

/// The use of session `digest` at `now`, ending one idle period later.
fn used(digest: u8, now: i64) -> SessionUse {
    SessionUse {
        digest: dg(digest),
        at: at(now),
        ends_at: at(now + idle_ms()),
    }
}

/// Adds a user created at `T0` and returns the id.
fn add(idx: &mut Index, name: &str) -> UserId {
    idx.add_user(&HOST, &new_user(name, Role::Viewer, T0))
        .unwrap()
}

/// Logs `user` in (their `password_changed_at` is `T0`), asserting the insert.
fn sign_in(idx: &mut Index, user: UserId, digest: u8, now: i64) {
    let r = idx
        .insert_session_for_login(&login(user, digest, now, T0, None), at(now))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
}

fn n(idx: &Index, table: &str) -> i64 {
    idx.conn
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn has_session(idx: &Index, digest: u8) -> bool {
    idx.find_session(&dg(digest)).unwrap().is_some()
}

fn auth_gen(idx: &Index) -> i64 {
    idx.conn
        .query_row("SELECT n FROM auth_generation WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap()
}

fn index_gen(idx: &Index) -> i64 {
    idx.conn
        .query_row("SELECT generation FROM index_meta", [], |r| r.get(0))
        .unwrap()
}

pub(super) fn ready<F: Future>(f: F) -> F::Output {
    match pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("a TokenIndex future was not ready"),
    }
}

/// An index at version 5 holding three tokens (one revoked, one used), as a released build left it.
fn v5_with_tokens(f: &Fixture) {
    drop(Index::open_with(&f.path, &MIGRATIONS[..5], || {}).unwrap());
    let c = raw(&f.path);
    c.execute_batch(
        "INSERT INTO api_tokens (id, digest, name, created_at_ms, last_used_at_ms, revoked) \
         VALUES ('aaaaaaaa', zeroblob(32), 'one', 1700000000000, NULL, 0), \
                ('bbbbbbbb', x'0101010101010101010101010101010101010101010101010101010101010101', \
                 'two', 1700000000001, 1700000000500, 0), \
                ('cccccccc', zeroblob(32), 'three', 1700000000002, NULL, 1);",
    )
    .unwrap();
}

// ---- the migration and the token role ----

#[test]
fn migration_6_keeps_every_existing_token_and_makes_it_a_viewer() {
    let f = fixture();
    v5_with_tokens(&f);
    assert_eq!(
        raw(&f.path)
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        5
    );
    let mut idx = Index::open(&f.path).unwrap();
    let list = idx.list_tokens().unwrap();
    assert_eq!(list.len(), 3);
    let ids: Vec<&str> = list.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["aaaaaaaa", "bbbbbbbb", "cccccccc"]);
    assert!(list.iter().all(|t| t.role == Role::Viewer));
    assert_eq!(list[1].last_used_at, Some(at(1_700_000_000_500)));
    assert!(list[2].revoked && !list[0].revoked);
    let rec = idx
        .find_token(&TokenId::parse("bbbbbbbb").unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(rec.digest, [1; 32]);
    assert_eq!(rec.role, Role::Viewer);
    // The migration itself moved no generation: the counter starts at zero.
    assert_eq!(auth_gen(&idx), 0);
    assert_eq!(n(&idx, "users"), 0);
    assert_eq!(n(&idx, "sessions"), 0);
    // A token made after the migration may be an admin.
    idx.insert_token(&token("dddddddd", 4, Role::Admin))
        .unwrap();
    assert_eq!(
        idx.find_token(&TokenId::parse("dddddddd").unwrap())
            .unwrap()
            .unwrap()
            .role,
        Role::Admin
    );
}

fn token(id: &str, digest: u8, role: Role) -> NewToken {
    NewToken {
        id: TokenId::parse(id).unwrap(),
        digest: [digest; 32],
        name: TokenName::new("t").unwrap(),
        created_at: at(T0),
        role,
    }
}

#[test]
fn a_token_role_round_trips_through_insert_find_and_list() {
    let (_f, mut idx) = open_new();
    idx.insert_token(&token("aaaaaaaa", 1, Role::Viewer))
        .unwrap();
    idx.insert_token(&token("bbbbbbbb", 2, Role::Admin))
        .unwrap();
    for (id, role) in [("aaaaaaaa", Role::Viewer), ("bbbbbbbb", Role::Admin)] {
        let found = idx.find_token(&TokenId::parse(id).unwrap()).unwrap();
        assert_eq!(found.unwrap().role, role, "{id}");
    }
    let roles: Vec<Role> = idx.list_tokens().unwrap().iter().map(|t| t.role).collect();
    assert_eq!(roles, [Role::Viewer, Role::Admin]);
    // Through the port as well.
    let store = TokenIndex::new(idx);
    assert_eq!(
        ready(TokenStore::find(
            &store,
            &TokenId::parse("bbbbbbbb").unwrap()
        ))
        .unwrap()
        .unwrap()
        .role,
        Role::Admin
    );
    assert_eq!(
        ready(TokenAdmin::list(&store)).unwrap()[0].role,
        Role::Viewer
    );
}

#[test]
fn a_token_role_outside_1_and_2_is_refused_by_the_schema_and_a_stored_one_is_corrupt() {
    let (_f, idx) = open_new();
    for bad in [0_i64, 3, -1] {
        let r = idx.conn.execute(
            "INSERT INTO api_tokens (id, digest, name, created_at_ms, role) \
             VALUES ('aaaaaaaa', zeroblob(32), 'n', 1700000000000, ?1)",
            [bad],
        );
        assert!(r.is_err(), "role {bad}");
    }
    // A file edited outside SQLite (checks off for the edit): a typed error naming the column.
    idx.conn
        .execute_batch(
            "PRAGMA ignore_check_constraints = ON; \
             INSERT INTO api_tokens (id, digest, name, created_at_ms, role) \
             VALUES ('aaaaaaaa', zeroblob(32), 'n', 1700000000000, 9); \
             PRAGMA ignore_check_constraints = OFF;",
        )
        .unwrap();
    let id = TokenId::parse("aaaaaaaa").unwrap();
    assert!(matches!(
        idx.find_token(&id),
        Err(IndexError::CorruptTokenRow { field: "role" })
    ));
    assert!(matches!(
        idx.list_tokens(),
        Err(IndexError::CorruptTokenRow { field: "role" })
    ));
}

#[test]
fn a_newer_version_than_10_is_refused_and_the_file_is_untouched() {
    let f = fixture();
    drop(Index::open(&f.path).unwrap());
    raw(&f.path)
        .execute_batch("PRAGMA user_version = 11;")
        .unwrap();
    let before = snapshot(f.dir.path());
    let err = Index::open(&f.path).unwrap_err();
    assert!(
        matches!(
            err,
            IndexError::SchemaTooNew {
                found: 11,
                supported: 10
            }
        ),
        "{err:?}"
    );
    assert_eq!(before, snapshot(f.dir.path()));
}

#[test]
fn every_open_sets_foreign_keys_and_a_raw_user_delete_cascades_to_its_sessions() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, a, 2, T0 + 1);
    sign_in(&mut idx, b, 3, T0 + 2);
    let fk: i64 = idx
        .conn
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);
    // No explicit session delete: only the foreign key can remove them.
    idx.conn
        .execute("DELETE FROM users WHERE id = ?1", [a.get()])
        .unwrap();
    assert!(!has_session(&idx, 1) && !has_session(&idx, 2));
    assert!(has_session(&idx, 3), "another user's session stays");
    // A session of a user that does not exist is refused.
    let r = idx.conn.execute(
        "INSERT INTO sessions (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
         VALUES (zeroblob(32), 999, 1, 1, 1)",
        [],
    );
    assert!(r.is_err());
}

// ---- users ----

#[test]
fn a_user_round_trips_and_the_listing_is_oldest_first() {
    let (_f, mut idx) = open_new();
    let a = idx
        .add_user(&HOST, &new_user("alice", Role::Admin, T0))
        .unwrap();
    let b = idx
        .add_user(&HOST, &new_user("bob.2", Role::Viewer, T0 + 7))
        .unwrap();
    assert!(a.get() < b.get());
    let got = idx.find_user(a).unwrap().unwrap();
    assert_eq!(got.id, a);
    assert_eq!(got.name.as_str(), "alice");
    assert_eq!(got.role, Role::Admin);
    assert_eq!(got.password_hash.expose(), HASH);
    assert!(!got.disabled);
    assert_eq!(got.created_at, at(T0));
    assert_eq!(got.password_changed_at, at(T0));
    assert_eq!(got.preferences, UiPreferences::default());
    let list = idx.list_users().unwrap();
    let names: Vec<&str> = list.iter().map(|u| u.name.as_str()).collect();
    assert_eq!(names, ["alice", "bob.2"]);
    assert_eq!(list[1].created_at, at(T0 + 7));
    assert!(
        idx.find_user(UserId::new(b.get() + 100).unwrap())
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_duplicate_username_is_refused_and_writes_nothing() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let before = (n(&idx, "users"), auth_gen(&idx), index_gen(&idx));
    let err = idx
        .add_user(&HOST, &new_user("alice", Role::Admin, T0 + 5))
        .unwrap_err();
    assert!(matches!(err, IndexError::UserNameTaken), "{err:?}");
    assert_eq!((n(&idx, "users"), auth_gen(&idx), index_gen(&idx)), before);
    let kept = idx.find_user(a).unwrap().unwrap();
    assert_eq!(kept.role, Role::Viewer, "the first row is unchanged");
    // The port names it.
    let store = TokenIndex::new(idx);
    assert_eq!(
        ready(store.add(&HOST, &new_user("alice", Role::Viewer, T0))),
        Err(AddUserError::NameTaken)
    );
}

#[test]
fn the_user_table_holds_at_most_64_users() {
    let (_f, mut idx) = open_new();
    for i in 0..MAX_USERS {
        add(&mut idx, &format!("user{i}"));
    }
    assert_eq!(n(&idx, "users"), 64);
    let err = idx
        .add_user(&HOST, &new_user("one-more", Role::Viewer, T0))
        .unwrap_err();
    assert!(
        matches!(err, IndexError::TooManyUsers { max: 64 }),
        "{err:?}"
    );
    assert_eq!(n(&idx, "users"), 64);
    // A taken name at the cap is still reported as taken.
    let err = idx
        .add_user(&HOST, &new_user("user3", Role::Viewer, T0))
        .unwrap_err();
    assert!(matches!(err, IndexError::UserNameTaken), "{err:?}");
    let store = TokenIndex::new(idx);
    assert_eq!(
        ready(store.add(&HOST, &new_user("one-more", Role::Viewer, T0))),
        Err(AddUserError::Full)
    );
}

#[test]
fn ids_are_never_reused_after_a_delete() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("bob")),
            &UserChange::Delete,
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Changed
    );
    let c = add(&mut idx, "carol");
    assert!(c.get() > b.get() && b.get() > a.get(), "{a} {b} {c}");
}

#[test]
fn preferences_round_trip_and_nothing_else_changes() {
    let (_f, mut idx) = open_new();
    let a = idx
        .add_user(&HOST, &new_user("alice", Role::Admin, T0))
        .unwrap();
    let other = add(&mut idx, "bob");
    sign_in(&mut idx, a, 1, T0);
    let before = idx.find_user(a).unwrap().unwrap();
    let prefs = UiPreferences::new(12, 200, 100, 30, 4).unwrap();
    assert_eq!(
        idx.set_user_preferences(&dg(1), a, &prefs, at(T0)).unwrap(),
        ChangeOutcome::Changed
    );
    let after = idx.find_user(a).unwrap().unwrap();
    assert_eq!(after.preferences, prefs);
    assert_eq!(after.role, before.role);
    assert_eq!(after.password_hash.expose(), before.password_hash.expose());
    assert_eq!(after.password_changed_at, before.password_changed_at);
    assert_eq!(after.disabled, before.disabled);
    assert!(has_session(&idx, 1), "a preference change ends no session");
    assert_eq!(
        idx.find_user(other).unwrap().unwrap().preferences,
        UiPreferences::default()
    );
    let missing = UserId::new(other.get() + 50).unwrap();
    assert_eq!(
        idx.set_user_preferences(&dg(1), missing, &prefs, at(T0))
            .unwrap(),
        ChangeOutcome::NotFound
    );
    // Through the port.
    sign_in(&mut idx, other, 2, T0);
    let store = TokenIndex::new(idx);
    assert_eq!(
        ready(UserStore::set_preferences(
            &store,
            &dg(2),
            other,
            &UiPreferences::default(),
            at(T0)
        )),
        Ok(ChangeOutcome::Changed)
    );
    assert_eq!(ready(UserStore::list(&store)).unwrap().len(), 2);
    assert_eq!(
        ready(UserStore::find(&store, a))
            .unwrap()
            .unwrap()
            .preferences,
        prefs
    );
}

#[test]
fn set_password_is_strictly_greater_and_ends_that_users_sessions_only() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, a, 2, T0);
    sign_in(&mut idx, b, 3, T0);
    let new_hash = phc("$argon2id$v=19$m=65536,t=3,p=1$bmV3c2FsdA$bmV3aGFzaA");
    // (now, the stored value afterwards): the same millisecond, the past and the future.
    let mut want = T0;
    for now in [T0, T0 - 5_000, T0 + 9_000_000, T0 + 9_000_000] {
        want = (want + 1).max(now);
        let r = idx
            .change_user(
                &HOST,
                &UserRef::Name(uname("alice")),
                &UserChange::Password {
                    hash: new_hash.clone(),
                    origin: PasswordOrigin::Chosen,
                },
                at(now),
            )
            .unwrap();
        assert_eq!(r, UserChangeOutcome::Changed);
        let got = idx.find_user(a).unwrap().unwrap();
        assert_eq!(got.password_changed_at, at(want), "now {now}");
        assert_eq!(got.password_hash.expose(), new_hash.expose());
    }
    assert!(!has_session(&idx, 1) && !has_session(&idx, 2));
    assert!(has_session(&idx, 3), "bob's session stays");
    assert_eq!(
        idx.find_user(b).unwrap().unwrap().password_hash.expose(),
        HASH
    );
}

#[test]
fn rehash_replaces_the_hash_only_and_keeps_the_timestamp_and_every_session() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, a, 2, T0);
    let new_hash = phc("$argon2id$v=19$m=65536,t=3,p=1$bmV3c2FsdA$bmV3aGFzaA");
    let r = idx
        .rehash_user_password(&uname("alice"), &phc(HASH), &new_hash)
        .unwrap();
    assert_eq!(r, ChangeOutcome::Changed);
    let got = idx.find_user(a).unwrap().unwrap();
    assert_eq!(got.password_hash.expose(), new_hash.expose());
    assert_eq!(
        got.password_changed_at,
        at(T0),
        "the timestamp is not bumped"
    );
    assert!(
        has_session(&idx, 1) && has_session(&idx, 2),
        "sessions survive"
    );
    // The login's own guarded insert, conditioned on the unchanged timestamp, still inserts.
    let r = idx
        .insert_session_for_login(&login(a, 3, T0 + 5, T0, None), at(T0 + 5))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
}

#[test]
fn rehash_with_a_stale_old_hash_or_an_unknown_name_writes_nothing() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 1, T0);
    let other = phc("$argon2id$v=19$m=65536,t=3,p=1$b3RoZXJzYWx0$b3RoZXJoYXNo");
    let new_hash = phc("$argon2id$v=19$m=65536,t=3,p=1$bmV3c2FsdA$bmV3aGFzaA");
    let r = idx
        .rehash_user_password(&uname("alice"), &other, &new_hash)
        .unwrap();
    assert_eq!(r, ChangeOutcome::NotFound);
    let r = idx
        .rehash_user_password(&uname("nobody"), &phc(HASH), &new_hash)
        .unwrap();
    assert_eq!(r, ChangeOutcome::NotFound);
    let got = idx.find_user(a).unwrap().unwrap();
    assert_eq!(got.password_hash.expose(), HASH);
    assert!(has_session(&idx, 1));
}

#[test]
fn a_change_to_an_unknown_name_changes_and_deletes_nothing() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 1, T0);
    let before = (auth_gen(&idx), index_gen(&idx));
    let ghost = uname("ghost");
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(ghost.clone()),
            &UserChange::Password {
                hash: phc(HASH),
                origin: PasswordOrigin::Chosen
            },
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::NotFound
    );
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(ghost.clone()),
            &UserChange::Role(Role::Admin),
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::NotFound
    );
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(ghost.clone()),
            &UserChange::Disable,
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::NotFound
    );
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(ghost.clone()),
            &UserChange::Delete,
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::NotFound
    );
    assert!(has_session(&idx, 1));
    assert_eq!((auth_gen(&idx), index_gen(&idx)), before);
}

#[test]
fn set_role_changes_only_the_role_and_ends_the_sessions_of_that_user() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, a, 2, T0);
    sign_in(&mut idx, b, 3, T0);
    // The same role again is no change of rights: nobody is logged out.
    let before = (auth_gen(&idx), index_gen(&idx));
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("alice")),
            &UserChange::Role(Role::Viewer),
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Same
    );
    assert_eq!(n(&idx, "sessions"), 3);
    assert_eq!((auth_gen(&idx), index_gen(&idx)), before);
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("alice")),
            &UserChange::Role(Role::Admin),
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Changed
    );
    let u = idx.find_user(a).unwrap().unwrap();
    assert_eq!(u.role, Role::Admin);
    assert_eq!(u.password_changed_at, at(T0));
    assert!(!u.disabled);
    assert!(!has_session(&idx, 1) && !has_session(&idx, 2));
    assert!(has_session(&idx, 3), "another user's session stays");
    // Down again ends them too.
    sign_in(&mut idx, a, 4, T0);
    idx.change_user(
        &HOST,
        &UserRef::Name(uname("alice")),
        &UserChange::Role(Role::Viewer),
        at(T0),
    )
    .unwrap();
    assert!(!has_session(&idx, 4));
    assert_eq!(idx.find_user(a).unwrap().unwrap().role, Role::Viewer);
}

#[test]
fn disable_ends_the_sessions_keeps_the_row_and_blocks_a_login() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, b, 2, T0);
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("alice")),
            &UserChange::Disable,
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Changed
    );
    assert!(idx.find_user(a).unwrap().unwrap().disabled);
    assert!(!has_session(&idx, 1));
    assert!(has_session(&idx, 2));
    // A login verified before the disable lands after it: refused.
    let r = idx
        .insert_session_for_login(&login(a, 9, T0 + 1, T0, None), at(T0 + 1))
        .unwrap();
    assert_eq!(r, InsertOutcome::UserChanged);
    assert!(!has_session(&idx, 9));
    // A second disable still reports the user.
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("alice")),
            &UserChange::Disable,
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Changed
    );
}

#[test]
fn delete_removes_the_row_and_the_sessions_in_one_step() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, a, 2, T0);
    sign_in(&mut idx, b, 3, T0);
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("alice")),
            &UserChange::Delete,
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Changed
    );
    assert!(idx.find_user(a).unwrap().is_none());
    assert_eq!((n(&idx, "users"), n(&idx, "sessions")), (1, 1));
    assert!(has_session(&idx, 3));
    let r = idx
        .insert_session_for_login(&login(a, 9, T0, T0, None), at(T0))
        .unwrap();
    assert_eq!(
        r,
        InsertOutcome::UserChanged,
        "a deleted user cannot log in"
    );
}

#[test]
fn the_explicit_session_delete_does_not_need_the_foreign_key_pragma() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 1, T0);
    // Switch the pragma off on this connection (a test-only edit) and use the admin path.
    idx.conn
        .execute_batch("PRAGMA foreign_keys = OFF;")
        .unwrap();
    assert_eq!(
        idx.change_user(
            &HOST,
            &UserRef::Name(uname("alice")),
            &UserChange::Delete,
            at(T0)
        )
        .unwrap(),
        UserChangeOutcome::Changed
    );
    assert_eq!(n(&idx, "sessions"), 0, "the command deletes them itself");
}

// ---- sessions ----

#[test]
fn a_session_round_trips_by_digest() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 7, T0 + 10);
    let s = idx.find_session(&dg(7)).unwrap().unwrap();
    assert_eq!(s.digest.as_bytes(), &[7; 32]);
    assert_eq!(s.user_id, a);
    assert_eq!(s.created_at, at(T0 + 10));
    assert_eq!(s.last_seen, at(T0 + 10));
    assert_eq!(s.expires_at, at(T0 + 10 + idle_ms()));
    assert!(idx.find_session(&dg(8)).unwrap().is_none());
    // One digest, one row: a second insert of the same digest is a constraint, not a second row.
    let again = idx.insert_session_for_login(&login(a, 7, T0 + 11, T0, None), at(T0 + 11));
    assert!(
        matches!(
            again,
            Err(IndexError::Constraint {
                op: "insert session"
            })
        ),
        "{again:?}"
    );
    assert_eq!(n(&idx, "sessions"), 1);
}

#[test]
fn a_login_whose_user_changed_inserts_and_changes_nothing_else() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    // One live session to be revoked and one expired one to be pruned, had the login gone through.
    sign_in(&mut idx, a, 1, T0);
    idx.conn
        .execute(
            "INSERT INTO sessions (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
             VALUES (zeroblob(32), ?1, 1, 1, 2)",
            [a.get()],
        )
        .unwrap();
    let before = (n(&idx, "sessions"), auth_gen(&idx), index_gen(&idx));
    // The password changed after the verify (stored T0, expected T0 - 1 and T0 + 1).
    for stale in [T0 - 1, T0 + 1] {
        let r = idx
            .insert_session_for_login(&login(a, 5, T0 + 100, stale, Some(1)), at(T0 + 100))
            .unwrap();
        assert_eq!(r, InsertOutcome::UserChanged, "expected {stale}");
    }
    // A user that does not exist.
    let ghost = UserId::new(a.get() + 40).unwrap();
    let r = idx
        .insert_session_for_login(&login(ghost, 6, T0 + 100, T0, Some(1)), at(T0 + 100))
        .unwrap();
    assert_eq!(r, InsertOutcome::UserChanged);
    assert_eq!(
        (n(&idx, "sessions"), auth_gen(&idx), index_gen(&idx)),
        before,
        "nothing pruned, revoked, evicted or inserted, and no generation moved"
    );
    assert!(
        has_session(&idx, 1),
        "the presented session was not revoked"
    );
}

#[test]
fn the_ninth_session_of_a_user_evicts_the_oldest_and_no_other_users() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    sign_in(&mut idx, b, 100, T0);
    for k in 0..u8::try_from(MAX_SESSIONS_PER_USER).unwrap() {
        sign_in(&mut idx, a, k + 1, T0 + i64::from(k));
    }
    assert_eq!(n(&idx, "sessions"), 9, "8 of alice and 1 of bob");
    assert!(has_session(&idx, 1));
    sign_in(&mut idx, a, 50, T0 + 50);
    assert!(!has_session(&idx, 1), "the oldest is gone");
    for k in 2..=8 {
        assert!(has_session(&idx, k), "{k}");
    }
    assert!(has_session(&idx, 50) && has_session(&idx, 100));
    assert_eq!(n(&idx, "sessions"), 9);
    // A clock that stepped back: the new session has the oldest `last_seen` of all and is still
    // not the one evicted.
    sign_in(&mut idx, a, 51, T0 - 1_000_000);
    assert!(
        has_session(&idx, 51),
        "the new session survives its own login"
    );
    assert!(!has_session(&idx, 2));
}

#[test]
fn the_513th_session_evicts_the_oldest_overall() {
    let (_f, mut idx) = open_new();
    // 70 users hold 512 sessions between them (at most 8 each); the cap of 64 users is
    // the port's, so the rows are made directly.
    idx.conn
        .execute_batch(
            "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 70) \
             INSERT INTO users (name, role, password_hash, created_at_ms, password_changed_at_ms) \
             SELECT 'u' || i, 1, '$x', 1700000000000, 1700000000000 FROM c;",
        )
        .unwrap();
    for i in 0..MAX_SESSIONS {
        let uid = i64::try_from(i / 8 + 1).unwrap();
        let mut d = [0u8; 32];
        d[..8].copy_from_slice(&u64::try_from(i + 1).unwrap().to_be_bytes());
        idx.conn
            .execute(
                "INSERT INTO sessions (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
                 VALUES (?1, ?2, ?3, ?3, ?4)",
                rusqlite::params![d.as_slice(), uid, T0, T0 + abs_ms()],
            )
            .unwrap();
    }
    assert_eq!(n(&idx, "sessions"), 512);
    let newcomer = UserId::new(70).unwrap();
    sign_in(&mut idx, newcomer, 200, T0 + 1);
    assert_eq!(n(&idx, "sessions"), 512);
    assert!(has_session(&idx, 200), "the new session stays");
    let first = {
        let mut d = [0u8; 32];
        d[..8].copy_from_slice(&1u64.to_be_bytes());
        SessionDigest::from_bytes(d)
    };
    assert!(
        idx.find_session(&first).unwrap().is_none(),
        "the oldest went"
    );
    let second = {
        let mut d = [0u8; 32];
        d[..8].copy_from_slice(&2u64.to_be_bytes());
        SessionDigest::from_bytes(d)
    };
    assert!(idx.find_session(&second).unwrap().is_some());
}

/// The total cap follows the rule of the per-user one: the least recently used goes, never the new
/// session. It cannot be reached with 64 users, so the rows are made directly.
#[test]
fn over_the_total_cap_the_least_recently_used_goes_and_never_the_new_one() {
    let (_f, mut idx) = open_new();
    raw_users(&idx, 70);
    for i in 1..=MAX_SESSIONS {
        let uid = i64::try_from((i - 1) / 8 + 1).unwrap();
        let last_seen = if i == 300 { T0 + 1 } else { T0 + 1000 };
        raw_session(&idx, &big(i), uid, last_seen, T0 + abs_ms());
    }
    let newcomer = UserId::new(70).unwrap();
    // The clock jumped back: the new session has the oldest last use of all.
    sign_in(&mut idx, newcomer, 200, T0);
    assert!(has_session(&idx, 200));
    assert!(idx.find_session(&big(300)).unwrap().is_none());
    assert!(idx.find_session(&big(1)).unwrap().is_some());
    assert_eq!(n(&idx, "sessions"), 512);
}

#[test]
fn a_login_revokes_the_presented_session_and_prunes_the_expired_in_the_same_step() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    let b = add(&mut idx, "bob");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, b, 2, T0);
    // An expired session of bob's (absolute limit reached at the login's `now`).
    let now = T0 + abs_ms();
    idx.conn
        .execute(
            "INSERT INTO sessions (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
             VALUES (?1, ?2, ?3, ?3, ?3)",
            rusqlite::params![[9u8; 32].as_slice(), b.get(), now],
        )
        .unwrap();
    // Alice logs in again, presenting her old cookie.
    let r = idx
        .insert_session_for_login(&login(a, 3, now, T0, Some(1)), at(now))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
    assert!(!has_session(&idx, 1), "the presented session was revoked");
    assert!(has_session(&idx, 3));
    assert!(!has_session(&idx, 9), "the expired one was pruned");
    // Bob's other session (made at T0, so ended at `now`) is pruned too; that is the
    // job of the prune, and is not a side effect on a live session.
    assert!(!has_session(&idx, 2));
    // `None`: nothing is revoked.
    sign_in(&mut idx, a, 4, now + 1);
    assert!(has_session(&idx, 3) && has_session(&idx, 4));
    // A presented digest that exists nowhere is harmless; one equal to the new digest is not
    // deleted by its own login.
    let r = idx
        .insert_session_for_login(&login(a, 5, now + 2, T0, Some(99)), at(now + 2))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
    let r = idx
        .insert_session_for_login(&login(a, 6, now + 3, T0, Some(6)), at(now + 3))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
    assert!(has_session(&idx, 6));
}

#[test]
fn a_login_revokes_a_live_presented_session_and_only_that_one() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, a, 2, T0);
    let r = idx
        .insert_session_for_login(&login(a, 3, T0 + 10, T0, Some(1)), at(T0 + 10))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
    assert!(
        !has_session(&idx, 1),
        "the live presented session is revoked"
    );
    assert!(has_session(&idx, 2) && has_session(&idx, 3));
}

/// A digest for the bulk rows: the number in big-endian in the first 8 bytes.
fn big(i: usize) -> SessionDigest {
    let mut d = [0u8; 32];
    d[..8].copy_from_slice(&u64::try_from(i).unwrap().to_be_bytes());
    SessionDigest::from_bytes(d)
}

fn raw_session(idx: &Index, d: &SessionDigest, user: i64, last_seen: i64, expires: i64) {
    idx.conn
        .execute(
            "INSERT INTO sessions (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![d.as_bytes().as_slice(), user, T0, last_seen, expires],
        )
        .unwrap();
}

fn raw_users(idx: &Index, count: i64) {
    idx.conn
        .execute(
            "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < ?1) \
             INSERT INTO users (name, role, password_hash, created_at_ms, password_changed_at_ms) \
             SELECT 'u' || i, 1, '$x', 1700000000000, 1700000000000 FROM c",
            [count],
        )
        .unwrap();
}

/// The delete order of `insert_session_for_login` is prune, then revoke, then the per-user
/// eviction, then the global one. Each of the next three tests fails if one step moves.
#[test]
fn a_full_user_logging_in_over_a_presented_session_keeps_the_oldest() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    for d in 1..=8u8 {
        sign_in(&mut idx, a, d, T0 + i64::from(d));
    }
    let r = idx
        .insert_session_for_login(&login(a, 50, T0 + 100, T0, Some(5)), at(T0 + 100))
        .unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
    assert_eq!(n(&idx, "sessions"), 8, "7 others and the new one");
    assert!(!has_session(&idx, 5), "the presented one is revoked");
    assert!(
        has_session(&idx, 1),
        "the revoke freed the room; the oldest must not be evicted as well"
    );
    assert!(has_session(&idx, 50));
}

#[test]
fn a_user_with_an_expired_session_loses_only_that_one_to_the_login() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    for d in 1..=7u8 {
        sign_in(&mut idx, a, d, T0 + i64::from(d));
    }
    // The expired one was inserted last, so it is not the oldest by order.
    raw_session(&idx, &dg(90), a.get(), T0, T0 + 50);
    assert_eq!(n(&idx, "sessions"), 8);
    sign_in(&mut idx, a, 50, T0 + 100);
    assert!(!has_session(&idx, 90), "the expired one is pruned");
    for d in (1..=7u8).chain([50]) {
        assert!(
            has_session(&idx, d),
            "{d} must survive: only the expired goes"
        );
    }
    assert_eq!(n(&idx, "sessions"), 8);
}

#[test]
fn at_the_global_cap_an_expired_session_is_the_only_one_a_login_removes() {
    let (_f, mut idx) = open_new();
    raw_users(&idx, 70);
    // 511 live (8 per user over users 1 to 64), then one expired as the newest row.
    for i in 1..MAX_SESSIONS {
        let uid = i64::try_from((i - 1) / 8 + 1).unwrap();
        raw_session(&idx, &big(i), uid, T0, T0 + abs_ms());
    }
    raw_session(&idx, &big(9999), 1, T0, T0 + 50);
    assert_eq!(n(&idx, "sessions"), 512);
    let newcomer = UserId::new(70).unwrap();
    sign_in(&mut idx, newcomer, 200, T0 + 100);
    assert_eq!(n(&idx, "sessions"), 512);
    assert!(
        idx.find_session(&big(9999)).unwrap().is_none(),
        "expired pruned"
    );
    assert!(
        idx.find_session(&big(1)).unwrap().is_some(),
        "no live session was evicted"
    );
    assert!(has_session(&idx, 200));
}

#[test]
fn at_the_global_cap_a_revoked_session_makes_room_so_nothing_is_evicted() {
    let (_f, mut idx) = open_new();
    raw_users(&idx, 70);
    for i in 1..=MAX_SESSIONS {
        let uid = i64::try_from((i - 1) / 8 + 1).unwrap();
        raw_session(&idx, &big(i), uid, T0, T0 + abs_ms());
    }
    assert_eq!(n(&idx, "sessions"), 512);
    let newcomer = UserId::new(70).unwrap();
    let mut l = login(newcomer, 200, T0 + 100, T0, None);
    l.revoke = Some(big(100));
    let r = idx.insert_session_for_login(&l, at(T0 + 100)).unwrap();
    assert_eq!(r, InsertOutcome::Inserted);
    assert_eq!(n(&idx, "sessions"), 512);
    assert!(idx.find_session(&big(100)).unwrap().is_none());
    assert!(
        idx.find_session(&big(1)).unwrap().is_some(),
        "the oldest survives: the revoke already made room"
    );
}

#[test]
fn set_password_at_the_last_storable_instant_is_refused_and_writes_nothing() {
    let max = UnixMs::MAX.as_i64();
    let new_hash = phc("$argon2id$v=19$m=65536,t=3,p=1$bmV3c2FsdA$bmV3aGFzaA");
    // old = MAX - 1: the largest legal result is MAX, whatever `now` is.
    for now in [T0, max] {
        let (_f2, mut i2) = open_new();
        let id2 = i2
            .add_user(&HOST, &new_user("edge", Role::Viewer, max - 1))
            .unwrap();
        assert_eq!(
            i2.change_user(
                &HOST,
                &UserRef::Name(uname("edge")),
                &UserChange::Password {
                    hash: new_hash.clone(),
                    origin: PasswordOrigin::Chosen
                },
                at(now)
            )
            .unwrap(),
            UserChangeOutcome::Changed
        );
        assert_eq!(
            i2.find_user(id2).unwrap().unwrap().password_changed_at,
            at(max)
        );
        // Now at the limit: the next change is refused, with nothing written and no session lost.
        raw_session(&i2, &dg(1), id2.get(), T0, T0 + abs_ms());
        let gens = (auth_gen(&i2), index_gen(&i2));
        let err = i2
            .change_user(
                &HOST,
                &UserRef::Name(uname("edge")),
                &UserChange::Password {
                    hash: phc(HASH),
                    origin: PasswordOrigin::Chosen,
                },
                at(now),
            )
            .unwrap_err();
        assert!(matches!(err, IndexError::PasswordTimeExhausted), "{err:?}");
        assert!(has_session(&i2, 1), "the refused change ended no session");
        let u = i2.find_user(id2).unwrap().unwrap();
        assert_eq!(u.password_hash.expose(), new_hash.expose());
        assert_eq!(u.password_changed_at, at(max));
        assert_eq!((auth_gen(&i2), index_gen(&i2)), gens);
        // An unknown name is still NotFound, not the new error.
        assert_eq!(
            i2.change_user(
                &HOST,
                &UserRef::Name(uname("ghost")),
                &UserChange::Password {
                    hash: phc(HASH),
                    origin: PasswordOrigin::Chosen
                },
                at(now)
            )
            .unwrap(),
            UserChangeOutcome::NotFound
        );
    }
    let msg = IndexError::PasswordTimeExhausted.to_string();
    assert!(msg.contains("cannot move past"), "{msg}");
    assert!(!IndexError::PasswordTimeExhausted.is_transient());
}

#[test]
fn delete_session_reports_whether_it_existed() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 1, T0);
    sign_in(&mut idx, a, 2, T0);
    assert!(idx.delete_session(&dg(1)).unwrap());
    assert!(!idx.delete_session(&dg(1)).unwrap());
    assert!(!has_session(&idx, 1) && has_session(&idx, 2));
    let store = TokenIndex::new(idx);
    assert_eq!(ready(SessionStore::delete(&store, &dg(2))), Ok(true));
}

#[test]
fn flush_last_seen_never_moves_backwards_and_never_recreates_a_session() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 1, T0 + 100);
    sign_in(&mut idx, a, 2, T0 + 100);
    let last = |idx: &Index, d: u8| idx.find_session(&dg(d)).unwrap().unwrap().last_seen;
    let ends = |idx: &Index, d: u8| idx.find_session(&dg(d)).unwrap().unwrap().expires_at;
    let before = auth_gen(&idx);
    idx.flush_sessions_last_seen(&[used(1, T0 + 5_000), used(2, T0 + 50), used(77, T0 + 9_000)])
        .unwrap();
    assert_eq!(last(&idx, 1), at(T0 + 5_000), "moved forward");
    assert_eq!(last(&idx, 2), at(T0 + 100), "not backwards");
    assert!(!has_session(&idx, 77), "a missing session is not recreated");
    assert_eq!(n(&idx, "sessions"), 2);
    assert_eq!(
        auth_gen(&idx),
        before,
        "a last_seen write moves no generation"
    );
    // Equal: unchanged. An empty list takes no write transaction.
    let mut same_moment = used(1, T0 + 5_000);
    same_moment.ends_at = at(T0 + 6_000);
    idx.flush_sessions_last_seen(&[same_moment]).unwrap();
    let g = index_gen(&idx);
    idx.flush_sessions_last_seen(&[]).unwrap();
    assert_eq!(index_gen(&idx), g);
    // The end moves with the use, and only with it.
    assert_eq!(ends(&idx, 1), at(T0 + 5_000 + idle_ms()));
    assert_eq!(ends(&idx, 2), at(T0 + 100 + idle_ms()));
}

#[test]
fn prune_expired_uses_now_greater_or_equal_for_both_limits() {
    // (created, last_seen, now, pruned?): absolute at, below and above the limit; idle at,
    // below and above it.
    let abs = abs_ms();
    let idle = idle_ms();
    let cases = [
        ("abs: now == expires", T0, T0, T0 + abs, true),
        (
            "abs: now == expires - 1",
            T0,
            T0 + abs - 1,
            T0 + abs - 1,
            false,
        ),
        ("abs: now == expires + 1", T0, T0 + abs, T0 + abs + 1, true),
        ("idle: now == last_seen + idle", T0, T0, T0 + idle, true),
        (
            "idle: now == last_seen + idle - 1",
            T0,
            T0,
            T0 + idle - 1,
            false,
        ),
        (
            "idle: now == last_seen + idle + 1",
            T0,
            T0,
            T0 + idle + 1,
            true,
        ),
    ];
    for (label, created, last_seen, now, pruned) in cases {
        let (_f, mut idx) = open_new();
        let a = add(&mut idx, "alice");
        idx.conn
            .execute(
                "INSERT INTO sessions (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    [1u8; 32].as_slice(),
                    a.get(),
                    created,
                    last_seen,
                    (last_seen + idle).min(created + abs)
                ],
            )
            .unwrap();
        let got = idx.prune_expired_sessions(at(now)).unwrap();
        assert_eq!(got, u64::from(pruned), "{label}");
        assert_eq!(has_session(&idx, 1), !pruned, "{label}");
    }
}

#[test]
fn prune_expired_deletes_only_the_expired_and_counts_them() {
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    // Three live, three ended (the end alone decides, whatever `last_seen` says).
    let now = T0 + idle_ms() + 5;
    let put = |idx: &Index, d: u8, last_seen: i64, expires: i64| {
        idx.conn
            .execute(
                "INSERT INTO sessions (digest, user_id, created_at_ms, last_seen_ms, expires_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![[d; 32].as_slice(), a.get(), T0, last_seen, expires],
            )
            .unwrap();
    };
    for d in 1..=3 {
        put(&idx, d, now - 10, now + 10_000);
    }
    put(&idx, 4, T0, now - 5);
    put(&idx, 5, now, now - 1);
    put(&idx, 6, now - 10, now);
    let before = auth_gen(&idx);
    assert_eq!(idx.prune_expired_sessions(at(now)).unwrap(), 3);
    assert_eq!(n(&idx, "sessions"), 3);
    for d in 1..=3 {
        assert!(has_session(&idx, d), "{d}");
    }
    assert!(
        auth_gen(&idx) > before,
        "deleting sessions moves the generation"
    );
    // Nothing to prune: zero, and no write transaction.
    let g = index_gen(&idx);
    assert_eq!(idx.prune_expired_sessions(at(now)).unwrap(), 0);
    assert_eq!(index_gen(&idx), g);
    // Through the port.
    let store = TokenIndex::new(idx);
    assert_eq!(ready(store.prune_expired(at(now + 100_000_000))), Ok(3));
}

// ---- the ports ----

#[test]
fn every_user_and_session_port_method_runs_on_the_adapter() {
    let (_f, idx) = open_new();
    let store = TokenIndex::new(idx);
    let id = ready(store.add(&HOST, &new_user("alice", Role::Viewer, T0))).unwrap();
    let alice = uname("alice");
    assert_eq!(
        ready(UserStore::find(&store, id))
            .unwrap()
            .unwrap()
            .name
            .as_str(),
        "alice"
    );
    assert_eq!(ready(UserStore::list(&store)).unwrap().len(), 1);
    let l = login(id, 1, T0, T0, None);
    assert_eq!(
        ready(store.insert_for_login(&l, at(T0))),
        Ok(InsertOutcome::Inserted)
    );
    assert!(ready(SessionStore::find(&store, &dg(1))).unwrap().is_some());
    assert_eq!(ready(store.flush_last_seen(&[used(1, T0 + 1)])), Ok(()));
    assert_eq!(
        ready(store.change(
            &HOST,
            &UserRef::Name(alice.clone()),
            &UserChange::Role(Role::Admin),
            at(T0)
        )),
        Ok(UserChangeOutcome::Changed)
    );
    assert_eq!(
        ready(store.change(
            &HOST,
            &UserRef::Name(alice.clone()),
            &UserChange::Password {
                hash: phc(HASH),
                origin: PasswordOrigin::Chosen
            },
            at(T0 + 2)
        )),
        Ok(UserChangeOutcome::Changed)
    );
    assert!(ready(SessionStore::find(&store, &dg(1))).unwrap().is_none());
    assert_eq!(
        ready(store.change(
            &HOST,
            &UserRef::Name(alice.clone()),
            &UserChange::Disable,
            at(T0)
        )),
        Ok(UserChangeOutcome::Changed)
    );
    assert_eq!(
        ready(UserAdmin::change(
            &store,
            &HOST,
            &UserRef::Name(alice.clone()),
            &UserChange::Delete,
            at(T0)
        )),
        Ok(UserChangeOutcome::Changed)
    );
    assert_eq!(
        ready(UserAdmin::change(
            &store,
            &HOST,
            &UserRef::Name(alice.clone()),
            &UserChange::Delete,
            at(T0)
        )),
        Ok(UserChangeOutcome::NotFound)
    );
}

#[test]
fn a_store_failure_reaches_the_port_as_the_cause_that_was_observed() {
    use crate::auth::store_error as map;
    assert_eq!(map(&IndexError::Busy { op: "x" }), AuthStoreError::Busy);
    for cause in [
        CorruptRow::UnknownRole(7),
        CorruptRow::InvalidUsername,
        CorruptRow::InvalidPasswordHash,
        CorruptRow::InvalidPreferences,
        CorruptRow::InvalidField,
    ] {
        assert_eq!(
            map(&IndexError::CorruptAuthRow { cause }),
            AuthStoreError::Corrupt(cause)
        );
    }
    assert_eq!(
        map(&IndexError::Sqlite {
            op: "x",
            code: None
        }),
        AuthStoreError::Unavailable
    );
    assert_eq!(
        map(&IndexError::Constraint { op: "x" }),
        AuthStoreError::Unavailable
    );
}

#[test]
fn the_new_error_variants_say_what_happened_and_carry_no_row_data() {
    let taken = IndexError::UserNameTaken.to_string();
    assert!(
        taken.contains("already exists") && !taken.contains("alice"),
        "{taken}"
    );
    let full = IndexError::TooManyUsers { max: 64 }.to_string();
    assert!(full.contains("64"), "{full}");
    let bad = IndexError::CorruptAuthRow {
        cause: CorruptRow::UnknownRole(9),
    }
    .to_string();
    assert!(bad.contains("unknown role code 9"), "{bad}");
    assert!(!IndexError::UserNameTaken.is_transient());
}

// ---- corrupt rows: one test per cause ----

fn raw_user(idx: &Index, sql_values: &str) {
    idx.conn
        .execute_batch(&format!(
            "PRAGMA ignore_check_constraints = ON; \
             INSERT INTO users (id, name, role, password_hash, disabled, created_at_ms, \
             password_changed_at_ms, preferences) VALUES {sql_values}; \
             PRAGMA ignore_check_constraints = OFF;"
        ))
        .unwrap();
}

fn corrupt_of(r: Result<impl std::fmt::Debug, IndexError>) -> CorruptRow {
    match r {
        Err(IndexError::CorruptAuthRow { cause }) => cause,
        other => panic!("not a corrupt row: {other:?}"),
    }
}

#[test]
fn a_stored_user_row_that_is_not_valid_is_refused_with_its_cause() {
    let cases: [(&str, CorruptRow); 8] = [
        (
            "'alice', 9, '$h', 0, 1700000000000, 1700000000000, '{}'",
            CorruptRow::UnknownRole(9),
        ),
        (
            "'BAD NAME', 1, '$h', 0, 1700000000000, 1700000000000, '{}'",
            CorruptRow::InvalidUsername,
        ),
        (
            "'alice', 1, 'nodollar', 0, 1700000000000, 1700000000000, '{}'",
            CorruptRow::InvalidPasswordHash,
        ),
        (
            "'alice', 1, '$h', 0, 1700000000000, 1700000000000, '{bad'",
            CorruptRow::InvalidPreferences,
        ),
        (
            "'alice', 1, '$h', 0, 1700000000000, 1700000000000, '{\"grid_max\": 99}'",
            CorruptRow::InvalidPreferences,
        ),
        (
            "'alice', 1, '$h', 2, 1700000000000, 1700000000000, '{}'",
            CorruptRow::InvalidField,
        ),
        (
            "'alice', 1, '$h', 0, 5, 1700000000000, '{}'",
            CorruptRow::InvalidField,
        ),
        (
            "'alice', 1, '$h', 0, 1700000000000, 99999999999999, '{}'",
            CorruptRow::InvalidField,
        ),
    ];
    for (i, (values, want)) in cases.iter().enumerate() {
        let (_f, idx) = open_new();
        raw_user(&idx, &format!("(7, {values})"));
        let id = UserId::new(7).unwrap();
        assert_eq!(corrupt_of(idx.find_user(id)), *want, "case {i} find");
        assert_eq!(corrupt_of(idx.list_users()), *want, "case {i} list");
    }
}

#[test]
fn a_user_id_that_is_not_positive_and_a_bad_session_row_are_invalid_fields() {
    let (_f, idx) = open_new();
    raw_user(
        &idx,
        "(-3, 'alice', 1, '$h', 0, 1700000000000, 1700000000000, '{}')",
    );
    assert_eq!(corrupt_of(idx.list_users()), CorruptRow::InvalidField);
    let (_f, idx) = open_new();
    raw_user(
        &idx,
        "(7, 'alice', 1, '$h', 0, 1700000000000, 1700000000000, '{}')",
    );
    for (mark, is_ok) in [(0, true), (1, true), (2, false)] {
        idx.conn
            .execute_batch(&format!(
                "PRAGMA ignore_check_constraints = ON; UPDATE users SET must_change_password = {mark};"
            ))
            .unwrap();
        assert_eq!(idx.list_users().is_ok(), is_ok, "{mark}");
    }
    assert_eq!(corrupt_of(idx.list_users()), CorruptRow::InvalidField);
    for (owner_row, created, seen, expires) in [
        (-1_i64, T0, T0, T0),
        (7, 5, T0, T0),
        (7, T0, 5, T0),
        (7, T0, T0, 99_999_999_999_999),
    ] {
        idx.conn
            .execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM sessions;")
            .unwrap();
        idx.conn
            .execute(
                "INSERT INTO sessions VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![[1u8; 32].as_slice(), owner_row, created, seen, expires],
            )
            .unwrap();
        assert_eq!(
            corrupt_of(idx.find_session(&dg(1))),
            CorruptRow::InvalidField,
            "{owner_row} {created} {seen} {expires}"
        );
    }
}

// ---- every CHECK, at its boundary ----

fn accepts(idx: &Index, stmt: &str) -> bool {
    // Each probe runs in a savepoint-free way: the row is removed again by the caller's table
    // reset, and a failure leaves nothing.
    idx.conn.execute_batch(stmt).is_ok()
}

#[test]
fn every_check_of_the_new_tables_refuses_one_past_its_edge_and_accepts_the_edge() {
    let name = |k: usize| "a".repeat(k);
    let hash = |k: usize| format!("${}", "h".repeat(k - 1));
    let prefs = |k: usize| format!("{{{}}}", " ".repeat(k - 2));
    let user = |n: &str, role: i64, h: &str, dis: i64, p: &str| {
        format!(
            "INSERT INTO users (name, role, password_hash, disabled, created_at_ms, \
             password_changed_at_ms, preferences) VALUES ('{n}', {role}, '{h}', {dis}, 1, 1, '{p}');"
        )
    };
    // (label, statement, accepted)
    let mut cases: Vec<(String, String, bool)> = Vec::new();
    for (k, ok) in [(0, false), (1, true), (32, true), (33, false)] {
        cases.push((
            format!("name len {k}"),
            user(&name(k), 1, "$h", 0, "{}"),
            ok,
        ));
    }
    for (r, ok) in [(0, false), (1, true), (2, true), (3, false), (-1, false)] {
        cases.push((format!("role {r}"), user("a", r, "$h", 0, "{}"), ok));
    }
    for (k, ok) in [(0, false), (1, true), (256, true), (257, false)] {
        let h = if k == 0 { String::new() } else { hash(k) };
        cases.push((format!("hash len {k}"), user("a", 1, &h, 0, "{}"), ok));
    }
    for (d, ok) in [(0, true), (1, true), (2, false), (-1, false)] {
        cases.push((format!("disabled {d}"), user("a", 1, "$h", d, "{}"), ok));
    }
    for (m, ok) in [(0, true), (1, true), (2, false), (-1, false)] {
        cases.push((
            format!("must change {m}"),
            format!(
                "INSERT INTO users (name, role, password_hash, created_at_ms, \
                 password_changed_at_ms, must_change_password) VALUES ('a', 1, '$h', 1, 1, {m});"
            ),
            ok,
        ));
    }
    for (k, ok) in [(2, true), (2048, true), (2049, false)] {
        cases.push((
            format!("preferences len {k}"),
            user("a", 1, "$h", 0, &prefs(k)),
            ok,
        ));
    }
    for (k, ok) in [(31, false), (32, true), (33, false)] {
        cases.push((
            format!("session digest len {k}"),
            format!(
                "INSERT INTO users (id, name, role, password_hash, created_at_ms, \
                 password_changed_at_ms) VALUES (1, 'a', 1, '$h', 1, 1); \
                 INSERT INTO sessions VALUES (zeroblob({k}), 1, 1, 1, 1);"
            ),
            ok,
        ));
    }
    for (id, ok) in [(1, true), (2, false), (0, false)] {
        cases.push((
            format!("auth_keys id {id}"),
            format!("INSERT INTO auth_keys VALUES ({id}, zeroblob(32));"),
            ok,
        ));
        cases.push((
            format!("auth_generation id {id}"),
            format!("INSERT OR REPLACE INTO auth_generation VALUES ({id}, 0);"),
            ok,
        ));
    }
    for (k, ok) in [(31, false), (32, true), (33, false)] {
        cases.push((
            format!("csrf key len {k}"),
            format!("INSERT INTO auth_keys VALUES (1, zeroblob({k}));"),
            ok,
        ));
    }
    for (r, ok) in [(0, false), (1, true), (2, true), (3, false)] {
        cases.push((
            format!("token role {r}"),
            format!(
                "INSERT INTO api_tokens (id, digest, name, created_at_ms, role) \
                 VALUES ('aaaaaaaa', zeroblob(32), 'n', 1, {r});"
            ),
            ok,
        ));
    }
    for (label, stmt, ok) in cases {
        let (_f, idx) = open_new();
        assert_eq!(accepts(&idx, &stmt), ok, "{label}");
    }
}

#[test]
fn the_schema_is_strict_and_a_text_session_id_does_not_fit_the_digest_column() {
    let (_f, idx) = open_new();
    for table in ["users", "sessions", "auth_keys", "auth_generation"] {
        let strict: i64 = idx
            .conn
            .query_row(
                &format!("SELECT strict FROM pragma_table_list('{table}')"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(strict, 1, "{table}");
    }
    idx.conn
        .execute_batch(
            "INSERT INTO users (id, name, role, password_hash, created_at_ms, \
             password_changed_at_ms) VALUES (1, 'a', 1, '$h', 1, 1);",
        )
        .unwrap();
    // A 43-character base64url session id as text: refused by STRICT before the length check.
    let r = idx.conn.execute(
        "INSERT INTO sessions VALUES (?1, 1, 1, 1, 1)",
        ["A".repeat(43)],
    );
    assert!(r.is_err());
}

// ---- no plaintext session id or password ----

fn columns(idx: &Index, table: &str) -> Vec<(String, String)> {
    let mut s = idx
        .conn
        .prepare(&format!(
            "SELECT name, type FROM pragma_table_info('{table}') ORDER BY cid"
        ))
        .unwrap();
    s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn no_column_stores_a_plaintext_session_id_or_a_password() {
    let (_f, idx) = open_new();
    let want_users = [
        ("id", "INTEGER"),
        ("name", "TEXT"),
        ("role", "INTEGER"),
        ("password_hash", "TEXT"),
        ("disabled", "INTEGER"),
        ("created_at_ms", "INTEGER"),
        ("password_changed_at_ms", "INTEGER"),
        ("preferences", "TEXT"),
        ("must_change_password", "INTEGER"),
    ];
    let want_sessions = [
        ("digest", "BLOB"),
        ("user_id", "INTEGER"),
        ("created_at_ms", "INTEGER"),
        ("last_seen_ms", "INTEGER"),
        ("expires_at_ms", "INTEGER"),
    ];
    let own = |v: &[(&str, &str)]| -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    };
    assert_eq!(columns(&idx, "users"), own(&want_users));
    assert_eq!(columns(&idx, "sessions"), own(&want_sessions));
    assert_eq!(
        columns(&idx, "auth_keys"),
        own(&[("id", "INTEGER"), ("csrf_key", "BLOB")])
    );
    assert_eq!(
        columns(&idx, "auth_generation"),
        own(&[("id", "INTEGER"), ("n", "INTEGER")])
    );
    // By name, over every table of the schema: nothing says session id, password, csrf token or
    // secret, except the names that hold a hash, a time, a mark and the per-install key.
    let allowed = [
        "password_hash",
        "password_changed_at_ms",
        "must_change_password",
        "csrf_key",
    ];
    let mut stmt = idx
        .conn
        .prepare(
            "SELECT m.name, p.name FROM sqlite_master m, pragma_table_info(m.name) p \
             WHERE m.type = 'table'",
        )
        .unwrap();
    let pairs: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(pairs.len() > 20);
    for (table, col) in pairs {
        if allowed.contains(&col.as_str()) {
            continue;
        }
        for bad in [
            "password",
            "passwd",
            "secret",
            "csrf",
            "cookie",
            "session_id",
            "plain",
        ] {
            assert!(!col.contains(bad), "{table}.{col}");
        }
        if table == "sessions" {
            assert_ne!(
                col, "id",
                "sessions has no `id` column; the key is a digest"
            );
        }
    }
    // And behaviourally: what a login stores is the digest the caller gave, and a distinctive
    // password hash is stored as given and nowhere else in a session row.
    drop(stmt);
    drop(idx);
    let (_f, mut idx) = open_new();
    let a = add(&mut idx, "alice");
    sign_in(&mut idx, a, 0xAB, T0);
    let row: Vec<u8> = idx
        .conn
        .query_row("SELECT digest FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(row, vec![0xAB; 32]);
    let leaked: i64 = idx
        .conn
        .query_row(
            "SELECT count(*) FROM sessions WHERE instr(CAST(digest AS TEXT), 'alice') > 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
}

// ---- the authentication generation ----

#[test]
fn the_auth_generation_moves_on_every_change_that_matters_and_on_nothing_else() {
    let (_f, mut idx) = open_new();
    let g0 = auth_gen(&idx);
    assert_eq!(g0, 0);
    let step = |idx: &Index, g: &mut i64, what: &str, moved: bool| {
        let now = auth_gen(idx);
        assert_eq!(now > *g, moved, "{what}: {g} -> {now}");
        *g = now;
    };
    let mut g = g0;
    let a = add(&mut idx, "alice");
    step(&idx, &mut g, "user insert", true);
    sign_in(&mut idx, a, 1, T0);
    step(&idx, &mut g, "session insert", true);
    idx.flush_sessions_last_seen(&[used(1, T0 + 99)]).unwrap();
    step(&idx, &mut g, "last_seen flush", false);
    idx.set_user_preferences(&dg(1), a, &UiPreferences::default(), at(T0 + 99))
        .unwrap();
    step(&idx, &mut g, "user update (preferences)", true);
    idx.change_user(
        &HOST,
        &UserRef::Name(uname("alice")),
        &UserChange::Role(Role::Admin),
        at(T0),
    )
    .unwrap();
    step(&idx, &mut g, "user update (role)", true);
    // The role change ended the session (ADR 0020 section 2); a new one for the next step.
    sign_in(&mut idx, a, 1, T0);
    step(&idx, &mut g, "session insert again", true);
    idx.delete_session(&dg(1)).unwrap();
    step(&idx, &mut g, "session delete", true);
    idx.insert_token(&token("aaaaaaaa", 1, Role::Viewer))
        .unwrap();
    step(&idx, &mut g, "token insert", true);
    idx.touch_token(&TokenId::parse("aaaaaaaa").unwrap(), at(T0 + 1_000_000))
        .unwrap();
    step(&idx, &mut g, "token last_used", false);
    idx.revoke_token(&TokenId::parse("aaaaaaaa").unwrap())
        .unwrap();
    step(&idx, &mut g, "token revoke", true);
    idx.conn
        .execute_batch("UPDATE api_tokens SET role = 2;")
        .unwrap();
    step(&idx, &mut g, "token role", true);
    idx.conn
        .execute_batch("UPDATE api_tokens SET digest = zeroblob(32);")
        .unwrap();
    step(&idx, &mut g, "token digest", true);
    idx.conn
        .execute_batch("UPDATE api_tokens SET name = 'renamed';")
        .unwrap();
    step(&idx, &mut g, "token name", false);
    idx.conn.execute_batch("DELETE FROM api_tokens;").unwrap();
    step(&idx, &mut g, "token delete", true);
    idx.conn
        .execute_batch("INSERT INTO auth_keys VALUES (1, zeroblob(32));")
        .unwrap();
    step(&idx, &mut g, "auth_keys insert (first start)", false);
    idx.conn
        .execute_batch("UPDATE auth_keys SET csrf_key = randomblob(32);")
        .unwrap();
    step(&idx, &mut g, "auth_keys rotate", true);
    idx.change_user(
        &HOST,
        &UserRef::Name(uname("alice")),
        &UserChange::Delete,
        at(T0),
    )
    .unwrap();
    step(&idx, &mut g, "user delete", true);
}

// ---- query plans ----

fn plan_text(idx: &Index, stmt: &str, args: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    let mut s = idx
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {stmt}"))
        .unwrap();
    s.query_map(args, |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn populated() -> (Fixture, Index) {
    let (f, mut idx) = open_new();
    for i in 0..5 {
        let u = add(&mut idx, &format!("user{i}"));
        sign_in(&mut idx, u, u8::try_from(i).unwrap() + 1, T0 + i64::from(i));
    }
    (f, idx)
}

#[test]
fn the_session_lookup_by_digest_searches_an_index() {
    let (_f, idx) = populated();
    let d = [1u8; 32];
    let p = plan_text(&idx, sql::FIND_SESSION.text(), &[&d.as_slice()]);
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].starts_with("SEARCH sessions USING INDEX sqlite_autoindex_sessions_1")
            && p[0].contains("digest=?"),
        "{p:?}"
    );
    let p = plan_text(&idx, sql::DELETE_SESSION, &[&d.as_slice()]);
    assert!(
        p.iter()
            .any(|l| l.contains("USING INDEX sqlite_autoindex_sessions_1")),
        "{p:?}"
    );
    assert!(!p.iter().any(|l| l.starts_with("SCAN sessions")), "{p:?}");
}

#[test]
fn the_user_lookups_search_an_index() {
    let (_f, idx) = populated();
    let p = plan_text(&idx, sql::FIND_USER.text(), &[&1_i64]);
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].starts_with("SEARCH users USING INTEGER PRIMARY KEY"),
        "{p:?}"
    );
    let p = plan_text(&idx, sql::USER_NAME_EXISTS.text(), &[&"user1"]);
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].starts_with("SEARCH users USING COVERING INDEX sqlite_autoindex_users_1"),
        "{p:?}"
    );
    let p = plan_text(&idx, sql::USER_BY_NAME.text(), &[&"user1"]);
    assert!(
        p[0].starts_with("SEARCH users USING COVERING INDEX"),
        "{p:?}"
    );
    // The changes search by the row id; none scans the users table.
    for stmt in [
        sql::SET_PASSWORD,
        sql::SET_ROLE,
        sql::DISABLE_USER,
        sql::ENABLE_USER,
        sql::DELETE_USER,
    ] {
        let args: Vec<&dyn rusqlite::ToSql> = match stmt {
            sql::SET_PASSWORD => vec![&1_i64, &"$h", &1_i64, &2_i64, &0_i64],
            sql::SET_ROLE => vec![&1_i64, &1_i64],
            _ => vec![&1_i64],
        };
        let p = plan_text(&idx, stmt, &args);
        assert!(
            p.iter()
                .any(|l| l.contains("SEARCH users USING INTEGER PRIMARY KEY")),
            "{stmt}: {p:?}"
        );
        assert!(
            !p.iter().any(|l| l.starts_with("SCAN users")),
            "{stmt}: {p:?}"
        );
    }
}

#[test]
fn the_per_user_session_statements_use_the_user_index() {
    let (_f, idx) = populated();
    let p = plan_text(&idx, sql::DELETE_SESSIONS_OF_USER, &[&1_i64]);
    assert!(p.iter().any(|l| l.contains("INDEX sessions_user")), "{p:?}");
    assert!(!p.iter().any(|l| l.starts_with("SCAN sessions")), "{p:?}");
    // The actor's session is looked up by its digest.
    for (stmt, more) in [(sql::ADMIN_OF_SESSION, 0), (sql::OWN_SESSION, 2)] {
        let digest = [0u8; 32];
        let digest = digest.as_slice();
        let args: [&dyn rusqlite::ToSql; 4] = [&digest, &1_i64, &1_i64, &1_i64];
        let p = plan_text(&idx, stmt.text(), &args[..2 + more]);
        assert!(!p.iter().any(|l| l.starts_with("SCAN")), "{p:?}");
    }
    let p = plan_text(
        &idx,
        sql::EVICT_USER_SESSIONS,
        &[&1_i64, &7_i64, &[0u8; 32].as_slice()],
    );
    assert!(p.iter().any(|l| l.contains("INDEX sessions_user")), "{p:?}");
}

// ---- mutation checks, named ----
//
// Each guard above is killed by a named test:
// - `insert_session_for_login` condition (password_changed / disabled / exists): the three
//   `UserChanged` cases of `a_login_whose_user_changed_...` and `disable_ends_...`.
// - "only when a row was inserted" (the early `return Ok(None)`): the same test, which compares
//   the row counts and both generations before and after.
// - per-user eviction OFFSET 7 of the others, forced off / 8: `the_ninth_session_...` (8 stay, the ninth
//   evicts exactly one).
// - global eviction OFFSET 511 of the others: `the_513th_session_...`.
// - prune inside the login, removed: `a_login_revokes_..._prunes_...` (session 9).
// - revoke removed / `digest <> new` removed: the same test (sessions 1 and 6).
// - the end's `<=` turned `<`: `prune_expired_uses_now_greater_or_equal_...` (both `==` rows).
// - `MAX(?3, old + 1)` turned `?3`: `set_password_is_strictly_greater_...` (the same-millisecond row).
// - `end_sessions` removed from the password, disable or delete change: the three tests that
//   check the sessions with the foreign key off or on (`the_explicit_session_delete_...`).
// - Reorderings of the delete order (prune, revoke, per-user eviction, global eviction):
//   per-user eviction before the revoke: `a_full_user_logging_in_over_a_presented_session_...`;
//   global eviction before the revoke: `at_the_global_cap_a_revoked_session_makes_room_...`;
//   prune after both evictions: `a_user_with_an_expired_session_...` and
//   `at_the_global_cap_an_expired_session_is_the_only_one_...`.
// - SET_PASSWORD guard `< ?4` removed, or the exhausted check removed:
//   `set_password_at_the_last_storable_instant_...` and `adversary_291`.
// - NameTaken check removed: `a_duplicate_username_...` (the UNIQUE would then be a Constraint).
// - cap `>=` turned `>`: `the_user_table_holds_at_most_64_users`.
