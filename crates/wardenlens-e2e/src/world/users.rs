//! The changes of users in the fake world (#881, #880): the rules of the index (ADR 0020 section 4) that a page can meet, in
//! memory. The real rules and their tests are in `wardenlens-index`.

use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, UserAdmin,
};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{InsertOutcome, SessionDigest, SessionRecord};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, OwnPassword, UserChange, UserChangeError, UserChangeOutcome, UserRef,
};

use super::{Db, World, lock};

impl Db {
    /// The active admin whose live session `actor` is.
    fn acting_admin(&self, actor: &Actor, now: UnixMs) -> Option<UserId> {
        let Actor::Session(digest) = actor else {
            return None;
        };
        let alive = |s: &&SessionRecord| s.digest.ct_eq(digest) && !s.has_ended(now);
        let id = self.sessions.iter().find(alive)?.user_id;
        let admin = |u: &UserRecord| u.id == id && is_active_admin(u);
        self.users.iter().any(admin).then_some(id)
    }

    fn set_password(&mut self, id: UserId, hash: &PasswordHash, must_change: bool, now: UnixMs) {
        if let Some(u) = self.users.iter_mut().find(|u| u.id == id) {
            u.password_hash = hash.clone();
            u.must_change_password = must_change;
            // It moves at every new password, also when the fake clock stands still.
            let next = u.password_changed_at.as_i64().saturating_add(1);
            u.password_changed_at = UnixMs::new(next).map_or(now, |next| now.max(next));
        }
    }
}

fn is_active_admin(u: &UserRecord) -> bool {
    !u.disabled && u.role == Role::Admin
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "an in-memory fake of an async port"
)]
impl UserAdmin for World {
    async fn add(&self, actor: &Actor, user: &NewUser) -> Result<UserId, AddUserError> {
        let mut db = lock(&self.db);
        db.acting_admin(actor, user.now)
            .ok_or(AddUserError::ActorRefused)?;
        if db.users.iter().any(|u| u.name == user.name) {
            return Err(AddUserError::NameTaken);
        }
        let last = db.users.iter().map(|u| u.id.get()).max().unwrap_or(0);
        let id = UserId::new(last.saturating_add(1)).ok_or(AddUserError::Full)?;
        db.users.push(UserRecord {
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
    }

    async fn change(
        &self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> Result<UserChangeOutcome, UserChangeError> {
        let mut db = lock(&self.db);
        let by = db
            .acting_admin(actor, now)
            .ok_or(UserChangeError::ActorRefused)?;
        let found = db.users.iter_mut().find(|u| match user {
            UserRef::Id(id) => u.id == *id,
            UserRef::Name(name) => u.name == *name,
        });
        let Some(u) = found else {
            return Ok(UserChangeOutcome::NotFound);
        };
        let id = u.id;
        // The acting admin stays one, so no change here can take away the last.
        if id == by {
            return Err(UserChangeError::OwnAccount);
        }
        let same = match change {
            UserChange::Role(role) => std::mem::replace(&mut u.role, *role) == *role,
            UserChange::Enable => !std::mem::replace(&mut u.disabled, false),
            UserChange::Disable => std::mem::replace(&mut u.disabled, true),
            UserChange::Delete => {
                db.users.retain(|u| u.id != id);
                false
            }
            UserChange::Password { hash, origin } => {
                db.set_password(id, hash, origin.must_change(), now);
                false
            }
        };
        if same {
            return Ok(UserChangeOutcome::Same);
        }
        if !matches!(change, UserChange::Enable) {
            db.sessions.retain(|s| s.user_id != id);
        }
        Ok(UserChangeOutcome::Changed)
    }

    async fn change_own_password(
        &self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        let mut db = lock(&self.db);
        let id = new.session.user_id;
        let own =
            |s: &SessionRecord| s.digest.ct_eq(session) && s.user_id == id && !s.has_ended(now);
        let unchanged = |u: &UserRecord| {
            u.id == id && !u.disabled && u.password_changed_at == new.expected_password_changed_at
        };
        if !db.sessions.iter().any(own) || !db.users.iter().any(unchanged) {
            return Ok(InsertOutcome::UserChanged);
        }
        db.set_password(id, &new.hash, false, now);
        db.sessions.retain(|s| s.user_id != id);
        db.sessions.push(new.session.clone());
        Ok(InsertOutcome::Inserted)
    }

    /// Replaces the hash while it is still `old`; sessions stay.
    async fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        let mut db = lock(&self.db);
        let hit = db
            .users
            .iter_mut()
            .find(|u| u.name.as_str() == name.as_str() && u.password_hash.expose() == old.expose());
        Ok(match hit {
            Some(u) => {
                u.password_hash = new.clone();
                ChangeOutcome::Changed
            }
            None => ChangeOutcome::NotFound,
        })
    }
}
