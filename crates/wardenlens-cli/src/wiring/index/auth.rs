//! The authentication ports on the request-path handle (ADR 0009 section 5.2, #446).
//!
//! Every store step of the login and the session routes (the user read, the rehash, the session
//! insert, the `last_seen` write-through, the logout delete, the preferences write) runs on the
//! **blocking pool**, behind the **timed lock** (2 s on the injected monotonic clock) and the
//! **0.5 s scoped busy timeout** that `IndexCell` applies and restores (a drop guard inside the
//! index handle). So one step is at most 2 s + 0.5 s, plus the disk time of the write itself, and
//! the API's async `STORE_STEP` timeout around the port's future is a real bound: before this
//! the adapter was `TokenIndex`, whose futures are `ready(..)` of a blocking call and cannot time
//! out. A lock that did not come free by the deadline is [`AuthStoreError::Busy`] (the port's
//! documented cause for "the timed lock ran out"), a closure that panicked
//! [`AuthStoreError::Unavailable`]; SQLite's own errors keep the mapping of
//! [`wardenlens_index::store_error`].
//!
//! The two lookups that happen before the caller is known (the user list of a login and the
//! session row of a cookie) take the unauthenticated share of the lookup permits (they can never
//! use the 4 reserved for authenticated callers); every other step takes any of the 16.

use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, NewUser, SessionStore, UserAdmin, UserStore,
};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionRecord, SessionUse,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, OwnPassword, UserChange, UserChangeError, UserChangeOutcome, UserRef,
};
use wardenlens_index::{Index, IndexError, add_user_error, store_error, user_change_error};

use super::{RequestError, SharedIndex};

/// A step that never ran or did not finish: the lock timed out, or the closure failed.
pub(super) fn request_error(e: RequestError) -> AuthStoreError {
    match e {
        RequestError::Unavailable => AuthStoreError::Busy,
        RequestError::Failed => AuthStoreError::Unavailable,
    }
}

impl SharedIndex {
    async fn auth_read<R, F>(&self, work: F) -> Result<R, AuthStoreError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> Result<R, IndexError> + Send + 'static,
    {
        self.read(work)
            .await
            .map_err(request_error)?
            .map_err(|e| store_error(&e))
    }

    async fn auth_read_preauth<R, F>(&self, work: F) -> Result<R, AuthStoreError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> Result<R, IndexError> + Send + 'static,
    {
        self.read_preauth(work)
            .await
            .map_err(request_error)?
            .map_err(|e| store_error(&e))
    }

    async fn auth_write<R, F>(&self, work: F) -> Result<R, AuthStoreError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Index) -> Result<R, IndexError> + Send + 'static,
    {
        self.write(work)
            .await
            .map_err(request_error)?
            .map_err(|e| store_error(&e))
    }
}

impl UserStore for SharedIndex {
    async fn list(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        self.auth_read_preauth(Index::list_users).await
    }

    async fn list_authenticated(&self) -> Result<Vec<UserRecord>, AuthStoreError> {
        self.auth_read(Index::list_users).await
    }

    async fn find(&self, id: UserId) -> Result<Option<UserRecord>, AuthStoreError> {
        self.auth_read(move |i| i.find_user(id)).await
    }

    async fn set_preferences(
        &self,
        session: &SessionDigest,
        id: UserId,
        preferences: &UiPreferences,
        now: UnixMs,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        let (session, preferences) = (session.clone(), *preferences);
        self.auth_write(move |i| i.set_user_preferences(&session, id, &preferences, now))
            .await
    }
}

impl UserAdmin for SharedIndex {
    async fn add(&self, actor: &Actor, user: &NewUser) -> Result<UserId, AddUserError> {
        let (actor, user) = (actor.clone(), user.clone());
        self.write(move |i| i.add_user(&actor, &user))
            .await
            .map_err(|e| AddUserError::Store(request_error(e)))?
            .map_err(|e| add_user_error(&e))
    }

    async fn change(
        &self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> Result<UserChangeOutcome, UserChangeError> {
        let (actor, user, change) = (actor.clone(), user.clone(), change.clone());
        self.write(move |i| i.change_user(&actor, &user, &change, now))
            .await
            .map_err(|e| UserChangeError::Store(request_error(e)))?
            .map_err(|e| user_change_error(&e))
    }

    async fn change_own_password(
        &self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        let (session, new) = (session.clone(), new.clone());
        self.auth_write(move |i| i.change_own_password(&session, &new, now))
            .await
    }

    async fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> Result<ChangeOutcome, AuthStoreError> {
        let (name, old, new) = (name.clone(), old.clone(), new.clone());
        self.auth_write(move |i| i.rehash_user_password(&name, &old, &new))
            .await
    }
}

impl SessionStore for SharedIndex {
    async fn find(&self, digest: &SessionDigest) -> Result<Option<SessionRecord>, AuthStoreError> {
        let digest = digest.clone();
        self.auth_read_preauth(move |i| i.find_session(&digest))
            .await
    }

    /// The re-validation of an authenticated socket (ADR 0007 section 9): the authenticated
    /// share, never the pre-auth one.
    async fn find_authenticated(
        &self,
        digest: &SessionDigest,
    ) -> Result<Option<SessionRecord>, AuthStoreError> {
        let digest = digest.clone();
        self.auth_read(move |i| i.find_session(&digest)).await
    }

    async fn insert_for_login(
        &self,
        login: &LoginInsert,
        now: UnixMs,
    ) -> Result<InsertOutcome, AuthStoreError> {
        let login = login.clone();
        self.auth_write(move |i| i.insert_session_for_login(&login, now))
            .await
    }

    async fn delete(&self, digest: &SessionDigest) -> Result<bool, AuthStoreError> {
        let digest = digest.clone();
        self.auth_write(move |i| i.delete_session(&digest)).await
    }

    async fn flush_last_seen(&self, seen: &[SessionUse]) -> Result<(), AuthStoreError> {
        let seen = seen.to_vec();
        self.auth_write(move |i| i.flush_sessions_last_seen(&seen))
            .await
    }

    async fn count_active(&self, now: UnixMs) -> Result<Vec<(UserId, u32)>, AuthStoreError> {
        self.auth_read(move |i| i.count_active_sessions(now)).await
    }

    async fn prune_expired(&self, now: UnixMs) -> Result<u64, AuthStoreError> {
        self.auth_write(move |i| i.prune_expired_sessions(now))
            .await
    }
}
