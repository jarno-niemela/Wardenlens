use super::*;

/// One test per error variant (P6): the message names the observed cause and never a secret.
#[test]
fn every_error_variant_has_its_own_message() {
    let corrupt = [
        (CorruptRow::UnknownRole(9), "role code 9"),
        (CorruptRow::InvalidUsername, "username"),
        (CorruptRow::InvalidPasswordHash, "hash"),
        (CorruptRow::InvalidPreferences, "preferences"),
        (CorruptRow::InvalidField, "id, digest or time"),
    ];
    let mut seen = Vec::new();
    for (c, needle) in corrupt {
        let m = c.to_string();
        assert!(m.contains(needle), "{c:?}: {m}");
        assert!(!seen.contains(&m));
        seen.push(m);
    }
    let store = [
        (AuthStoreError::Busy, "busy"),
        (AuthStoreError::Unavailable, "unavailable"),
        (
            AuthStoreError::Corrupt(CorruptRow::InvalidUsername),
            "corrupt: stored username",
        ),
    ];
    let mut seen = Vec::new();
    for (e, needle) in store {
        let m = e.to_string();
        assert!(m.contains(needle), "{e:?}: {m}");
        assert!(!seen.contains(&m));
        seen.push(m);
    }
    let add = [
        (AddUserError::ActorRefused, "may not add users"),
        (AddUserError::NameTaken, "already exists"),
        (AddUserError::Full, "64 users"),
        (AddUserError::Store(AuthStoreError::Busy), "busy"),
    ];
    for (e, needle) in add {
        assert!(e.to_string().contains(needle), "{e:?}");
    }
}

#[test]
fn new_user_debug_hides_the_hash() {
    let u = NewUser {
        name: Username::parse("alice").unwrap(),
        role: Role::Viewer,
        password_hash: PasswordHash::new("$argon2id$SECRETSECRET").unwrap(),
        now: UnixMs::new(1_700_000_000_000).unwrap(),
        password_origin: crate::user_change::PasswordOrigin::Chosen,
    };
    assert!(!format!("{u:?}").contains("SECRET"));
}

struct Fake;
#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl SessionStore for Fake {
    async fn find(&self, _: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        Ok(None)
    }
    async fn insert_for_login(
        &self,
        _: &LoginInsert,
        _: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        Ok(InsertOutcome::UserChanged)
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
    ) -> Result<Vec<(crate::user::UserId, u32)>, AuthStoreError> {
        Ok(Vec::new())
    }
    async fn prune_expired(&self, _: UnixMs) -> Result<u64, AuthStoreError> {
        Ok(0)
    }
}
#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserStore for Fake {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        Ok(Vec::new())
    }
    async fn find(&self, _: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        Ok(None)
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
        _: &crate::user_change::Actor,
        _: &NewUser,
    ) -> Result<UserId, AddUserError> {
        Err(AddUserError::Full)
    }
    async fn change(
        &self,
        _: &crate::user_change::Actor,
        _: &crate::user_change::UserRef,
        _: &crate::user_change::UserChange,
        _: UnixMs,
    ) -> Result<crate::user_change::UserChangeOutcome, crate::user_change::UserChangeError> {
        Ok(crate::user_change::UserChangeOutcome::NotFound)
    }
    async fn change_own_password(
        &self,
        _: &SessionDigest,
        _: &crate::user_change::OwnPassword,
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

/// The ports are usable behind a fake (ARCH-3): an in-memory implementation compiles against
/// the traits as written.
#[test]
fn ports_are_implementable_by_a_fake() {
    fn assert_send<T: Send>(_: &T) {}
    let f = Fake;
    assert_send(&SessionStore::find(&f, &SessionDigest::from_bytes([0; 32])));
    assert_send(&UserStore::list(&f));
    let hash = PasswordHash::new("$x").unwrap();
    assert_send(&f.rehash_password(&Username::parse("a").unwrap(), &hash, &hash));
}
