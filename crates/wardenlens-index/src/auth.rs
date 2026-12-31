//! The users and sessions tables (ADR 0009 section 2.7; ticket #291).
//!
//! **Plain data access** (ADR 0004 section 9): nothing here hashes, parses or compares a secret.
//! The password hash is a PHC string the caller made; a session is stored by the digest the
//! caller computed. No column holds a plaintext session id or password (a schema test checks it).
//!
//! What changes a user is in [`user_changes`](crate::user_changes); here are the reads, the rehash
//! and the sessions.
//!
//! [`TokenIndex`] makes an [`Index`] the core [`UserStore`], [`UserAdmin`] and [`SessionStore`]
//! as well as the token ports. Its futures are already complete when returned (see `tokens`).

use std::future::Future;

use rusqlite::types::ValueRef;
use wardenlens_core::auth_store::{
    AddUserError, AuthStoreError, ChangeOutcome, CorruptRow, NewUser, SessionStore, UserAdmin,
    UserStore,
};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, MAX_SESSIONS, MAX_SESSIONS_PER_USER, SessionDigest, SessionRecord,
    SessionUse,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{MAX_USERS, PasswordHash, Role, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, OwnPassword, UserChange, UserChangeError, UserChangeOutcome, UserRef,
};

use crate::error::IndexError;
use crate::tokens::TokenIndex;
use crate::{Index, sql};

fn corrupt(cause: CorruptRow) -> IndexError {
    IndexError::CorruptAuthRow { cause }
}

fn read_err(op: &'static str) -> impl FnOnce(rusqlite::Error) -> IndexError {
    IndexError::sqlite(op)
}

fn int_col(row: &rusqlite::Row<'_>, idx: usize, op: &'static str) -> Result<i64, IndexError> {
    match row.get_ref(idx) {
        Ok(ValueRef::Integer(i)) => Ok(i),
        Ok(_) => Err(corrupt(CorruptRow::InvalidField)),
        Err(e) => Err(read_err(op)(e)),
    }
}

fn text_col<'r>(
    row: &'r rusqlite::Row<'_>,
    idx: usize,
    op: &'static str,
    cause: CorruptRow,
) -> Result<&'r str, IndexError> {
    match row.get_ref(idx) {
        Ok(ValueRef::Text(t)) => std::str::from_utf8(t).map_err(|_| corrupt(cause)),
        Ok(_) => Err(corrupt(cause)),
        Err(e) => Err(read_err(op)(e)),
    }
}

fn time_col(row: &rusqlite::Row<'_>, idx: usize, op: &'static str) -> Result<UnixMs, IndexError> {
    UnixMs::new(int_col(row, idx, op)?).map_err(|_| corrupt(CorruptRow::InvalidField))
}

fn user_id_col(
    row: &rusqlite::Row<'_>,
    idx: usize,
    op: &'static str,
) -> Result<UserId, IndexError> {
    UserId::new(int_col(row, idx, op)?).ok_or_else(|| corrupt(CorruptRow::InvalidField))
}

fn bool_col(row: &rusqlite::Row<'_>, idx: usize, op: &'static str) -> Result<bool, IndexError> {
    match int_col(row, idx, op)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(corrupt(CorruptRow::InvalidField)),
    }
}

fn decode_user(row: &rusqlite::Row<'_>, op: &'static str) -> Result<UserRecord, IndexError> {
    Ok(UserRecord {
        id: user_id_col(row, 0, op)?,
        name: Username::parse(text_col(row, 1, op, CorruptRow::InvalidUsername)?)
            .map_err(|_| corrupt(CorruptRow::InvalidUsername))?,
        role: Role::from_code(int_col(row, 2, op)?)
            .map_err(|e| corrupt(CorruptRow::UnknownRole(e.0)))?,
        password_hash: PasswordHash::new(text_col(row, 3, op, CorruptRow::InvalidPasswordHash)?)
            .map_err(|_| corrupt(CorruptRow::InvalidPasswordHash))?,
        disabled: bool_col(row, 4, op)?,
        created_at: time_col(row, 5, op)?,
        password_changed_at: time_col(row, 6, op)?,
        preferences: serde_json::from_str(text_col(row, 7, op, CorruptRow::InvalidPreferences)?)
            .map_err(|_| corrupt(CorruptRow::InvalidPreferences))?,
        must_change_password: bool_col(row, 8, op)?,
    })
}

fn outcome(changed: usize) -> ChangeOutcome {
    if changed > 0 {
        ChangeOutcome::Changed
    } else {
        ChangeOutcome::NotFound
    }
}

/// Stores a session; the number of rows. None when its user is gone or disabled, or when their
/// `password_changed_at` is not the `expected` one (`None`: the caller has checked it).
pub(crate) fn insert_session(
    w: &sql::WriteTx<'_>,
    op: &'static str,
    s: &SessionRecord,
    expected: Option<UnixMs>,
) -> Result<usize, IndexError> {
    let args = rusqlite::params![
        s.digest.as_bytes().as_slice(),
        s.user_id.get(),
        s.created_at.as_i64(),
        s.last_seen.as_i64(),
        s.expires_at.as_i64(),
        expected.map(UnixMs::as_i64)
    ];
    w.write(sql::INSERT_SESSION_FOR_LOGIN, args)
        .map_err(|e| match e.sqlite_error_code() {
            Some(rusqlite::ErrorCode::ConstraintViolation) => IndexError::Constraint { op },
            _ => IndexError::sqlite(op)(e),
        })
}

pub(crate) fn delete_ended(
    w: &sql::WriteTx<'_>,
    now: UnixMs,
    op: &'static str,
) -> Result<u64, IndexError> {
    let n = w
        .write(sql::PRUNE_EXPIRED, [now.as_i64()])
        .map_err(IndexError::sqlite(op))?;
    Ok(u64::try_from(n).unwrap_or(u64::MAX))
}

/// [`Index::list_users`] on any connection (the read-only handle uses it too).
pub(crate) fn list_users_on(db: &sql::Db) -> Result<Vec<UserRecord>, IndexError> {
    const OP: &str = "list users";
    let limit = i64::try_from(MAX_USERS).unwrap_or(i64::MAX);
    let mut stmt = sql::prepare(db, sql::LIST_USERS).map_err(read_err(OP))?;
    let mut rows = stmt.query([limit]).map_err(read_err(OP))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(read_err(OP))? {
        out.push(decode_user(row, OP)?);
    }
    Ok(out)
}

impl Index {
    /// Every user, oldest id first, at most [`MAX_USERS`].
    ///
    /// # Errors
    /// [`IndexError::CorruptAuthRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn list_users(&self) -> Result<Vec<UserRecord>, IndexError> {
        list_users_on(&self.conn)
    }

    /// One user by id; `None` when absent.
    ///
    /// # Errors
    /// [`IndexError::CorruptAuthRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn find_user(&self, id: UserId) -> Result<Option<UserRecord>, IndexError> {
        const OP: &str = "find user";
        let mut stmt = sql::prepare(&self.conn, sql::FIND_USER).map_err(read_err(OP))?;
        let mut rows = stmt.query([id.get()]).map_err(read_err(OP))?;
        match rows.next().map_err(read_err(OP))? {
            Some(row) => decode_user(row, OP).map(Some),
            None => Ok(None),
        }
    }

    /// Rewrites the hash of `name` while it is still `old`; no timestamp change, no session
    /// delete (a rehash, ADR 0009 section 5.2). A stale `old` or an unknown name is `NotFound`.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn rehash_user_password(
        &mut self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> Result<ChangeOutcome, IndexError> {
        const OP: &str = "rehash password";
        let mut out = ChangeOutcome::NotFound;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            let n = w
                .write(
                    sql::REHASH_PASSWORD,
                    rusqlite::params![name.as_str(), new.expose(), old.expose()],
                )
                .map_err(IndexError::sqlite(OP))?;
            out = outcome(n);
            Ok((n > 0).then_some(()))
        })?;
        Ok(out)
    }

    /// Looks a session up by digest; `None` when absent.
    ///
    /// # Errors
    /// [`IndexError::CorruptAuthRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn find_session(
        &self,
        digest: &SessionDigest,
    ) -> Result<Option<SessionRecord>, IndexError> {
        const OP: &str = "find session";
        let mut stmt = sql::prepare(&self.conn, sql::FIND_SESSION).map_err(read_err(OP))?;
        let mut rows = stmt
            .query([digest.as_bytes().as_slice()])
            .map_err(read_err(OP))?;
        let Some(row) = rows.next().map_err(read_err(OP))? else {
            return Ok(None);
        };
        Ok(Some(SessionRecord {
            digest: digest.clone(),
            user_id: user_id_col(row, 0, OP)?,
            created_at: time_col(row, 1, OP)?,
            last_seen: time_col(row, 2, OP)?,
            expires_at: time_col(row, 3, OP)?,
        }))
    }

    /// How many sessions have not ended at `now`, for each user who has any (at most
    /// [`MAX_USERS`](wardenlens_core::user::MAX_USERS) rows).
    ///
    /// # Errors
    /// [`IndexError::CorruptAuthRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn count_active_sessions(&self, now: UnixMs) -> Result<Vec<(UserId, u32)>, IndexError> {
        const OP: &str = "count sessions";
        let mut stmt =
            sql::prepare(&self.conn, sql::COUNT_ACTIVE_SESSIONS).map_err(read_err(OP))?;
        let mut rows = stmt.query([now.as_i64()]).map_err(read_err(OP))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(read_err(OP))? {
            out.push((user_id_col(row, 0, OP)?, row.get(1).map_err(read_err(OP))?));
        }
        Ok(out)
    }

    /// The login's session insert (ADR 0009 section 5.2), in one transaction: the insert while
    /// the user still has the verified `password_changed_at` and is not disabled; and, only when
    /// a row was inserted, `prune_expired(now)`, the revoke of the presented session and the
    /// eviction past [`MAX_SESSIONS_PER_USER`] and [`MAX_SESSIONS`] (the least recently used first,
    /// never the new one). Zero rows
    /// is [`InsertOutcome::UserChanged`] and nothing else is written.
    ///
    /// # Errors
    /// [`IndexError::Constraint`] (a digest that exists), [`IndexError::Busy`],
    /// [`IndexError::Sqlite`].
    pub fn insert_session_for_login(
        &mut self,
        login: &LoginInsert,
        now: UnixMs,
    ) -> Result<InsertOutcome, IndexError> {
        const OP: &str = "insert session";
        let s = &login.session;
        // The new session is counted by the `- 1` and excluded by its digest.
        let others = |cap: usize| i64::try_from(cap.saturating_sub(1)).unwrap_or(i64::MAX);
        let done = sql::write_tx_opt(&mut self.conn, OP, |w| {
            let n = insert_session(w, OP, s, Some(login.expected_password_changed_at))?;
            if n == 0 {
                // Rolled back: nothing evicted, pruned or revoked.
                return Ok(None);
            }
            delete_ended(w, now, OP)?;
            if let Some(presented) = &login.revoke {
                w.write(
                    sql::REVOKE_PRESENTED,
                    rusqlite::params![
                        presented.as_bytes().as_slice(),
                        s.digest.as_bytes().as_slice()
                    ],
                )
                .map_err(IndexError::sqlite(OP))?;
            }
            w.write(
                sql::EVICT_USER_SESSIONS,
                rusqlite::params![
                    s.user_id.get(),
                    others(MAX_SESSIONS_PER_USER),
                    s.digest.as_bytes().as_slice()
                ],
            )
            .map_err(IndexError::sqlite(OP))?;
            w.write(
                sql::EVICT_ALL_SESSIONS,
                rusqlite::params![others(MAX_SESSIONS), s.digest.as_bytes().as_slice()],
            )
            .map_err(IndexError::sqlite(OP))?;
            Ok(Some(()))
        })?;
        Ok(if done.is_some() {
            InsertOutcome::Inserted
        } else {
            InsertOutcome::UserChanged
        })
    }

    /// Deletes one session; `true` when it existed.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn delete_session(&mut self, digest: &SessionDigest) -> Result<bool, IndexError> {
        const OP: &str = "delete session";
        let mut existed = false;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            let n = w
                .write(sql::DELETE_SESSION, [digest.as_bytes().as_slice()])
                .map_err(IndexError::sqlite(OP))?;
            existed = n > 0;
            Ok((n > 0).then_some(()))
        })?;
        Ok(existed)
    }

    /// Stores each use (the last use and the new end), in one transaction. A session that is gone
    /// or has ended by then, or was used later already, is left as it is. An empty list takes no
    /// write lock.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn flush_sessions_last_seen(&mut self, seen: &[SessionUse]) -> Result<(), IndexError> {
        const OP: &str = "flush last seen";
        if seen.is_empty() {
            return Ok(());
        }
        sql::write_tx(&mut self.conn, OP, |w| {
            for usage in seen {
                w.write(
                    sql::FLUSH_LAST_SEEN,
                    rusqlite::params![
                        usage.digest.as_bytes().as_slice(),
                        usage.at.as_i64(),
                        usage.ends_at.as_i64()
                    ],
                )
                .map_err(IndexError::sqlite(OP))?;
            }
            Ok(())
        })
    }

    /// Deletes every session that has ended at `now` (`now >= expires_at`); returns how many.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn prune_expired_sessions(&mut self, now: UnixMs) -> Result<u64, IndexError> {
        const OP: &str = "prune sessions";
        let mut deleted = 0;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            deleted = delete_ended(w, now, OP)?;
            Ok((deleted > 0).then_some(()))
        })?;
        Ok(deleted)
    }
}

/// What a caller of the ports sees of a store failure: the cause kind, never row data. Public so
/// that another adapter over [`Index`] (the cli's request-path handle) maps errors the same way.
#[must_use]
pub fn store_error(e: &IndexError) -> AuthStoreError {
    match e {
        IndexError::Busy { .. } => AuthStoreError::Busy,
        IndexError::CorruptAuthRow { cause } => AuthStoreError::Corrupt(*cause),
        _ => AuthStoreError::Unavailable,
    }
}

/// [`store_error`] for [`UserAdmin::add`].
#[must_use]
pub fn add_user_error(e: &IndexError) -> AddUserError {
    match e {
        IndexError::ActorRefused => AddUserError::ActorRefused,
        IndexError::UserNameTaken => AddUserError::NameTaken,
        IndexError::TooManyUsers { .. } => AddUserError::Full,
        other => AddUserError::Store(store_error(other)),
    }
}

/// [`store_error`] for [`UserAdmin::change`].
#[must_use]
pub fn user_change_error(e: &IndexError) -> UserChangeError {
    match e {
        IndexError::ActorRefused => UserChangeError::ActorRefused,
        IndexError::OwnAccount => UserChangeError::OwnAccount,
        IndexError::LastAdmin => UserChangeError::LastAdmin,
        other => UserChangeError::Store(store_error(other)),
    }
}

impl UserStore for TokenIndex {
    fn list(&self) -> impl Future<Output = Result<Vec<UserRecord>, AuthStoreError>> + Send {
        std::future::ready(self.with(|i| i.list_users()).map_err(|e| store_error(&e)))
    }

    fn find(
        &self,
        id: UserId,
    ) -> impl Future<Output = Result<Option<UserRecord>, AuthStoreError>> + Send {
        std::future::ready(self.with(|i| i.find_user(id)).map_err(|e| store_error(&e)))
    }

    fn set_preferences(
        &self,
        session: &SessionDigest,
        id: UserId,
        preferences: &UiPreferences,
        now: UnixMs,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.set_user_preferences(session, id, preferences, now))
                .map_err(|e| store_error(&e)),
        )
    }
}

impl UserAdmin for TokenIndex {
    fn add(
        &self,
        actor: &Actor,
        user: &NewUser,
    ) -> impl Future<Output = Result<UserId, AddUserError>> + Send {
        std::future::ready(
            self.with(|i| i.add_user(actor, user))
                .map_err(|e| add_user_error(&e)),
        )
    }

    fn change(
        &self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> impl Future<Output = Result<UserChangeOutcome, UserChangeError>> + Send {
        std::future::ready(
            self.with(|i| i.change_user(actor, user, change, now))
                .map_err(|e| user_change_error(&e)),
        )
    }

    fn change_own_password(
        &self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> impl Future<Output = Result<InsertOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.change_own_password(session, new, now))
                .map_err(|e| store_error(&e)),
        )
    }

    fn rehash_password(
        &self,
        name: &Username,
        old: &PasswordHash,
        new: &PasswordHash,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.rehash_user_password(name, old, new))
                .map_err(|e| store_error(&e)),
        )
    }
}

impl SessionStore for TokenIndex {
    fn find(
        &self,
        digest: &SessionDigest,
    ) -> impl Future<Output = Result<Option<SessionRecord>, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.find_session(digest))
                .map_err(|e| store_error(&e)),
        )
    }

    fn insert_for_login(
        &self,
        login: &LoginInsert,
        now: UnixMs,
    ) -> impl Future<Output = Result<InsertOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.insert_session_for_login(login, now))
                .map_err(|e| store_error(&e)),
        )
    }

    fn delete(
        &self,
        digest: &SessionDigest,
    ) -> impl Future<Output = Result<bool, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.delete_session(digest))
                .map_err(|e| store_error(&e)),
        )
    }

    fn flush_last_seen(
        &self,
        seen: &[SessionUse],
    ) -> impl Future<Output = Result<(), AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.flush_sessions_last_seen(seen))
                .map_err(|e| store_error(&e)),
        )
    }

    fn count_active(
        &self,
        now: UnixMs,
    ) -> impl Future<Output = Result<Vec<(UserId, u32)>, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.count_active_sessions(now))
                .map_err(|e| store_error(&e)),
        )
    }

    fn prune_expired(
        &self,
        now: UnixMs,
    ) -> impl Future<Output = Result<u64, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.prune_expired_sessions(now))
                .map_err(|e| store_error(&e)),
        )
    }
}
