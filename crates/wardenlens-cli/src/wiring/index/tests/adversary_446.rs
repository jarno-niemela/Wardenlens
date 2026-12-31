//! Adversary, #446: the authentication ports on `SharedIndex` against the real index. The rehash
//! racing a password change (a CLI `user passwd` between the login's verification and its
//! rehash), and the scoped busy timeout restored after a step that ends in an error.

use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, SessionStore, UserAdmin, UserStore,
};
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionLimits, SessionRecord,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserId, Username};
use wardenlens_index::BUSY_TIMEOUT;

use super::*;
use wardenlens_core::user_change::{
    Actor, LastAdmin, PasswordOrigin, UserChange, UserChangeOutcome, UserRef,
};

/// The command line without `--force`.
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);

const OLD: &str =
    "$argon2id$v=19$m=8,t=1,p=1$BwcHBwcHBwcHBwcHBwcHBw$mj6aTXLJahH7iamslHMWIfh0NB+PxdSSxwJYCl2mROQ";
const CHANGED: &str =
    "$argon2id$v=19$m=8,t=1,p=1$CAgICAgICAgICAgICAgICA$mj6aTXLJahH7iamslHMWIfh0NB+PxdSSxwJYCl2mROQ";
const UPGRADED: &str = "$argon2id$v=19$m=65536,t=3,p=1$BwcHBwcHBwcHBwcHBwcHBw$C8a9U7dUMjWJSgCT2jkM0bCjecMhqTa0YLU4Spo/eWI";
const T0: i64 = 1_700_000_000_000;

fn at(ms: i64) -> UnixMs {
    UnixMs::new(ms).unwrap()
}

fn name(s: &str) -> Username {
    Username::parse(s).unwrap()
}

fn hash(s: &str) -> PasswordHash {
    PasswordHash::new(s).unwrap()
}

fn add(fx: &Fixture, user: &str) -> UserId {
    fx.background
        .lock_background()
        .add_user(
            &HOST,
            &NewUser {
                name: name(user),
                role: Role::Viewer,
                password_hash: hash(OLD),
                now: at(T0),
                password_origin: PasswordOrigin::Chosen,
            },
        )
        .unwrap()
}

fn login(user: UserId, d: u8) -> LoginInsert {
    LoginInsert {
        session: SessionRecord::start(
            SessionDigest::from_bytes([d; 32]),
            user,
            at(T0 + 10),
            &SessionLimits::DEFAULT,
        )
        .unwrap(),
        expected_password_changed_at: at(T0),
        revoke: None,
    }
}

fn restored(fx: &Fixture, what: &str) {
    assert_eq!(
        fx.background.lock_background().busy_timeout().unwrap(),
        BUSY_TIMEOUT,
        "{what}: the busy timeout is restored"
    );
    assert_eq!(fx.outstanding(), 0, "{what}: no closure left");
}

/// A password change lands between the login's verification and its rehash: the rehash must not
/// overwrite the new hash (`NotFound`, the stored hash stays the changed one) and the session
/// insert that follows must refuse (`UserChanged`, no row), so the old password cannot log in.
#[tokio::test]
async fn adv446_a_password_change_between_verify_and_rehash_wins() {
    let fx = Fixture::new(spin);
    let uid = add(&fx, "alice");
    let ix = fx.index.clone();
    // The CLI's `user passwd` (another caller of the index) commits first.
    assert_eq!(
        UserAdmin::change(
            &ix,
            &HOST,
            &UserRef::Name(name("alice")),
            &UserChange::Password {
                hash: hash(CHANGED),
                origin: PasswordOrigin::Chosen,
            },
            at(T0 + 5)
        )
        .await,
        Ok(UserChangeOutcome::Changed)
    );
    // The login's rehash, computed from the hash it verified.
    assert_eq!(
        UserAdmin::rehash_password(&ix, &name("alice"), &hash(OLD), &hash(UPGRADED)).await,
        Ok(ChangeOutcome::NotFound)
    );
    let stored = UserStore::find(&ix, uid).await.unwrap().unwrap();
    assert_eq!(stored.password_hash.expose(), CHANGED);
    assert_eq!(
        SessionStore::insert_for_login(&ix, &login(uid, 1), at(T0 + 10)).await,
        Ok(InsertOutcome::UserChanged)
    );
    assert!(
        SessionStore::find(&ix, &SessionDigest::from_bytes([1; 32]))
            .await
            .unwrap()
            .is_none()
    );
    restored(&fx, "race");
}

/// Steps that end in an index error (a duplicate session digest, a taken name, an unknown user)
/// map to their typed errors and restore the scoped busy timeout like a successful step.
#[tokio::test]
async fn adv446_a_step_ending_in_an_error_restores_the_busy_timeout() {
    let fx = Fixture::new(spin);
    let uid = add(&fx, "alice");
    let ix = fx.index.clone();
    let l = login(uid, 2);
    assert_eq!(
        SessionStore::insert_for_login(&ix, &l, at(T0 + 10)).await,
        Ok(InsertOutcome::Inserted)
    );
    let dup = SessionStore::insert_for_login(&ix, &l, at(T0 + 10)).await;
    assert_eq!(
        dup,
        Err(AuthStoreError::Unavailable),
        "a duplicate digest is refused"
    );
    restored(&fx, "duplicate digest");
    let taken = UserAdmin::add(
        &ix,
        &HOST,
        &NewUser {
            name: name("alice"),
            role: Role::Viewer,
            password_hash: hash(OLD),
            now: at(T0),
            password_origin: PasswordOrigin::Chosen,
        },
    )
    .await;
    assert_eq!(taken, Err(AddUserError::NameTaken));
    restored(&fx, "name taken");
    assert_eq!(
        UserAdmin::rehash_password(&ix, &name("nobody"), &hash(OLD), &hash(UPGRADED)).await,
        Ok(ChangeOutcome::NotFound)
    );
    restored(&fx, "unknown user");
}
