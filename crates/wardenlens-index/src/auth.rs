//! The users and sessions tables (ADR 0009 section 2.7; ticket #291).
//!
//! **Plain data access** (ADR 0004 section 9): nothing here hashes, parses or compares a secret.
//! The password hash is a PHC string the caller made; a session is stored by the digest the
//! caller computed. No column holds a plaintext session id or password (a schema test checks it).
//!
//! Every change that ends a user's access (`set_password`, `disable`, `delete`) or what they may
//! do (`set_role`) deletes that user's sessions in the same transaction, explicitly, so it does not depend on the foreign-key
//! cascade (which also exists, and has its own test).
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

fn decode_user(row: &rusqlite::Row<'_>, op: &'static str) -> Result<UserRecord, IndexError> {
    let disabled = match int_col(row, 4, op)? {
        0 => false,
        1 => true,
        _ => return Err(corrupt(CorruptRow::InvalidField)),
    };
    Ok(UserRecord {
        id: user_id_col(row, 0, op)?,
        name: Username::parse(text_col(row, 1, op, CorruptRow::InvalidUsername)?)
            .map_err(|_| corrupt(CorruptRow::InvalidUsername))?,
        role: Role::from_code(int_col(row, 2, op)?)
            .map_err(|e| corrupt(CorruptRow::UnknownRole(e.0)))?,
        password_hash: PasswordHash::new(text_col(row, 3, op, CorruptRow::InvalidPasswordHash)?)
            .map_err(|_| corrupt(CorruptRow::InvalidPasswordHash))?,
        disabled,
        created_at: time_col(row, 5, op)?,
        password_changed_at: time_col(row, 6, op)?,
        preferences: serde_json::from_str(text_col(row, 7, op, CorruptRow::InvalidPreferences)?)
            .map_err(|_| corrupt(CorruptRow::InvalidPreferences))?,
    })
}

fn count(db: &sql::Db, stmt: sql::ReadSql, arg: Option<&str>) -> Result<i64, IndexError> {
    let r = match arg {
        Some(a) => sql::query_row(db, stmt, [a], |r| r.get(0)),
        None => sql::query_row(db, stmt, [], |r| r.get(0)),
    };
    r.map_err(IndexError::sqlite("count users"))
}

/// What [`Index::set_user_role`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleChange {
    /// The user has the new role, and their sessions are deleted.
    Changed,
    /// The user already had this role; nothing changed and the sessions stay.
    Same,
    /// No such user; nothing changed.
    NotFound,
}

impl From<RoleChange> for ChangeOutcome {
    /// For the port, whose callers ask only whether the user has the role now.
    fn from(c: RoleChange) -> Self {
        match c {
            RoleChange::Changed | RoleChange::Same => Self::Changed,
            RoleChange::NotFound => Self::NotFound,
        }
    }
}

fn outcome(changed: usize) -> ChangeOutcome {
    if changed > 0 {
        ChangeOutcome::Changed
    } else {
        ChangeOutcome::NotFound
    }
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

    /// Replaces the user's preferences and nothing else.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn set_user_preferences(
        &mut self,
        id: UserId,
        preferences: &UiPreferences,
    ) -> Result<ChangeOutcome, IndexError> {
        const OP: &str = "set preferences";
        // Built by hand from the five validated numbers, so it cannot fail (a serialiser has an
        // error path that no input reaches); the read side parses it through core's validation.
        let fields = [
            ("grid_max", u16::from(preferences.grid_max())),
            ("tile_min_width", preferences.tile_min_width()),
            ("tile_min_height", preferences.tile_min_height()),
            ("recent_motion_minutes", preferences.recent_motion_minutes()),
            ("recap_speed", u16::from(preferences.recap_speed())),
        ];
        let members: Vec<String> = fields
            .iter()
            .map(|(k, v)| ["\"", k, "\":", &v.to_string()].concat())
            .collect();
        let doc = ["{", &members.join(","), "}"].concat();
        let mut out = ChangeOutcome::NotFound;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            let n = w
                .write(sql::SET_PREFERENCES, rusqlite::params![id.get(), doc])
                .map_err(IndexError::sqlite(OP))?;
            out = outcome(n);
            Ok((n > 0).then_some(()))
        })?;
        Ok(out)
    }

    /// Creates a user.
    ///
    /// # Errors
    /// [`IndexError::UserNameTaken`], [`IndexError::TooManyUsers`], [`IndexError::Constraint`],
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn add_user(&mut self, user: &NewUser) -> Result<UserId, IndexError> {
        const OP: &str = "add user";
        sql::write_tx(&mut self.conn, OP, |w| {
            if count(
                w.read_conn(),
                sql::USER_NAME_EXISTS,
                Some(user.name.as_str()),
            )? > 0
            {
                return Err(IndexError::UserNameTaken);
            }
            if usize::try_from(count(w.read_conn(), sql::USER_COUNT, None)?)
                .map_or(true, |n| n >= MAX_USERS)
            {
                return Err(IndexError::TooManyUsers { max: MAX_USERS });
            }
            w.write(
                sql::INSERT_USER,
                rusqlite::params![
                    user.name.as_str(),
                    user.role.code(),
                    user.password_hash.expose(),
                    user.now.as_i64()
                ],
            )
            .map_err(|e| match e.sqlite_error_code() {
                Some(rusqlite::ErrorCode::ConstraintViolation) => IndexError::Constraint { op: OP },
                _ => IndexError::sqlite(OP)(e),
            })?;
            UserId::new(w.read_conn().last_insert_rowid())
                .ok_or_else(|| corrupt(CorruptRow::InvalidField))
        })
    }

    /// Replaces the hash, sets `password_changed_at = max(now, old + 1)` and deletes the user's
    /// sessions, in one transaction.
    ///
    /// # Errors
    /// [`IndexError::PasswordTimeExhausted`] (nothing written), [`IndexError::Busy`],
    /// [`IndexError::Sqlite`].
    pub fn set_user_password(
        &mut self,
        name: &Username,
        hash: &PasswordHash,
        now: UnixMs,
    ) -> Result<ChangeOutcome, IndexError> {
        const OP: &str = "set password";
        let mut out = ChangeOutcome::NotFound;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            // Sessions first: the lookup by name needs the row, and a missing user deletes none.
            w.write(sql::DELETE_SESSIONS_OF_USER, [name.as_str()])
                .map_err(IndexError::sqlite(OP))?;
            let n = w
                .write(
                    sql::SET_PASSWORD,
                    rusqlite::params![
                        name.as_str(),
                        hash.expose(),
                        now.as_i64(),
                        UnixMs::MAX.as_i64()
                    ],
                )
                .map_err(IndexError::sqlite(OP))?;
            if n == 0 && count(w.read_conn(), sql::USER_NAME_EXISTS, Some(name.as_str()))? > 0 {
                // The user exists, so the guard refused: roll back (the sessions stay too).
                return Err(IndexError::PasswordTimeExhausted);
            }
            out = outcome(n);
            Ok((n > 0).then_some(()))
        })?;
        Ok(out)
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

    /// Changes the role. A change to another role also deletes the user's sessions, in the same
    /// transaction (ADR 0020 section 2); the same role again keeps them.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn set_user_role(&mut self, name: &Username, role: Role) -> Result<RoleChange, IndexError> {
        const OP: &str = "set role";
        let mut out = RoleChange::Changed;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            // Sessions first: afterwards the old role is gone and nothing says it was another one.
            w.write(
                sql::DELETE_SESSIONS_FOR_NEW_ROLE,
                rusqlite::params![name.as_str(), role.code()],
            )
            .map_err(IndexError::sqlite(OP))?;
            let n = w
                .write(sql::SET_ROLE, rusqlite::params![name.as_str(), role.code()])
                .map_err(IndexError::sqlite(OP))?;
            if n == 0 {
                let known = count(w.read_conn(), sql::USER_NAME_EXISTS, Some(name.as_str()))? > 0;
                out = if known {
                    RoleChange::Same
                } else {
                    RoleChange::NotFound
                };
            }
            Ok((n > 0).then_some(()))
        })?;
        Ok(out)
    }

    /// Disables the user and deletes their sessions, in one transaction.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn disable_user(&mut self, name: &Username) -> Result<ChangeOutcome, IndexError> {
        const OP: &str = "disable user";
        let mut out = ChangeOutcome::NotFound;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            w.write(sql::DELETE_SESSIONS_OF_USER, [name.as_str()])
                .map_err(IndexError::sqlite(OP))?;
            let n = w
                .write(sql::DISABLE_USER, [name.as_str()])
                .map_err(IndexError::sqlite(OP))?;
            out = outcome(n);
            Ok((n > 0).then_some(()))
        })?;
        Ok(out)
    }

    /// Deletes the user and their sessions, in one transaction.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn delete_user(&mut self, name: &Username) -> Result<ChangeOutcome, IndexError> {
        const OP: &str = "delete user";
        let mut out = ChangeOutcome::NotFound;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            w.write(sql::DELETE_SESSIONS_OF_USER, [name.as_str()])
                .map_err(IndexError::sqlite(OP))?;
            let n = w
                .write(sql::DELETE_USER, [name.as_str()])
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
            let n = w
                .write(
                    sql::INSERT_SESSION_FOR_LOGIN,
                    rusqlite::params![
                        s.digest.as_bytes().as_slice(),
                        s.user_id.get(),
                        s.created_at.as_i64(),
                        s.last_seen.as_i64(),
                        s.expires_at.as_i64(),
                        login.expected_password_changed_at.as_i64()
                    ],
                )
                .map_err(|e| match e.sqlite_error_code() {
                    Some(rusqlite::ErrorCode::ConstraintViolation) => {
                        IndexError::Constraint { op: OP }
                    }
                    _ => IndexError::sqlite(OP)(e),
                })?;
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
        id: UserId,
        preferences: &UiPreferences,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.set_user_preferences(id, preferences))
                .map_err(|e| store_error(&e)),
        )
    }
}

impl UserAdmin for TokenIndex {
    fn add(&self, user: &NewUser) -> impl Future<Output = Result<UserId, AddUserError>> + Send {
        std::future::ready(self.with(|i| i.add_user(user)).map_err(|e| match e {
            IndexError::UserNameTaken => AddUserError::NameTaken,
            IndexError::TooManyUsers { .. } => AddUserError::Full,
            other => AddUserError::Store(store_error(&other)),
        }))
    }

    fn set_password(
        &self,
        name: &Username,
        hash: &PasswordHash,
        now: UnixMs,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.set_user_password(name, hash, now))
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

    fn set_role(
        &self,
        name: &Username,
        role: Role,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.set_user_role(name, role).map(ChangeOutcome::from))
                .map_err(|e| store_error(&e)),
        )
    }

    fn disable(
        &self,
        name: &Username,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.disable_user(name))
                .map_err(|e| store_error(&e)),
        )
    }

    fn delete(
        &self,
        name: &Username,
    ) -> impl Future<Output = Result<ChangeOutcome, AuthStoreError>> + Send {
        std::future::ready(
            self.with(|i| i.delete_user(name))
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
