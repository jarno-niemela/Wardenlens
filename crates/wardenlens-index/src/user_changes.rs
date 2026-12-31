//! Changes to users and who may make them (ADR 0020 sections 2 and 4; ticket #923).
//!
//! Everything is decided inside the write transaction (`BEGIN IMMEDIATE`) that makes the change:
//! the actor is checked again, the active admins are counted before and after, and the logins of
//! the user end with it. SQLite has one writer at a time, across processes too, so neither two
//! requests nor a request and the command line can both pass on the same old state.

use rusqlite::params;
use wardenlens_core::auth_store::{ChangeOutcome, CorruptRow, NewUser};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::session::{InsertOutcome, SessionDigest};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{MAX_USERS, PasswordHash, UserId};
use wardenlens_core::user_change::{
    Actor, LastAdmin, OwnPassword, PasswordOrigin, UserChange, UserChangeOutcome, UserRef,
};

use crate::auth::insert_session;
use crate::error::IndexError;
use crate::{Index, sql};

/// The user of a query that returns at most one id.
fn one_user<P: rusqlite::Params>(
    w: &sql::WriteTx<'_>,
    op: &'static str,
    stmt: sql::ReadSql,
    args: P,
) -> Result<Option<UserId>, IndexError> {
    match sql::query_row(w.read_conn(), stmt, args, |r| r.get(0)) {
        Ok(id) => UserId::new(id).map(Some).ok_or(IndexError::CorruptAuthRow {
            cause: CorruptRow::InvalidField,
        }),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(IndexError::sqlite(op)(e)),
    }
}

fn count<P: rusqlite::Params>(
    w: &sql::WriteTx<'_>,
    op: &'static str,
    stmt: sql::ReadSql,
    args: P,
) -> Result<i64, IndexError> {
    sql::query_row(w.read_conn(), stmt, args, |r| r.get(0)).map_err(IndexError::sqlite(op))
}

/// The acting admin; `None` for the host. The one place that decides who may change users.
fn authorise(
    w: &sql::WriteTx<'_>,
    op: &'static str,
    actor: &Actor,
    now: UnixMs,
) -> Result<Option<UserId>, IndexError> {
    match actor {
        Actor::CommandLine(_) => Ok(None),
        Actor::Token(_) => Err(IndexError::ActorRefused),
        Actor::Session(digest) => {
            let args = params![digest.as_bytes().as_slice(), now.as_i64()];
            one_user(w, op, sql::ADMIN_OF_SESSION, args)?
                .map(Some)
                .ok_or(IndexError::ActorRefused)
        }
    }
}

/// Whether `session` is alive at `now` and belongs to the active user `id`, whose password was
/// last changed at `changed_at` if that is given.
fn is_own_session(
    w: &sql::WriteTx<'_>,
    op: &'static str,
    session: &SessionDigest,
    id: UserId,
    changed_at: Option<UnixMs>,
    now: UnixMs,
) -> Result<bool, IndexError> {
    let args = params![
        session.as_bytes().as_slice(),
        now.as_i64(),
        id.get(),
        changed_at.map(UnixMs::as_i64)
    ];
    Ok(count(w, op, sql::OWN_SESSION, args)? > 0)
}

fn end_sessions(w: &sql::WriteTx<'_>, op: &'static str, id: UserId) -> Result<(), IndexError> {
    w.write(sql::DELETE_SESSIONS_OF_USER, [id.get()])
        .map_err(IndexError::sqlite(op))?;
    Ok(())
}

/// Stores a new password of an existing user and ends their sessions.
fn set_password(
    w: &sql::WriteTx<'_>,
    op: &'static str,
    id: UserId,
    hash: &PasswordHash,
    origin: PasswordOrigin,
    now: UnixMs,
) -> Result<(), IndexError> {
    let args = params![
        id.get(),
        hash.expose(),
        now.as_i64(),
        UnixMs::MAX.as_i64(),
        origin.must_change()
    ];
    let n = w
        .write(sql::SET_PASSWORD, args)
        .map_err(IndexError::sqlite(op))?;
    if n == 0 {
        // The user exists, so the guard on the time refused.
        return Err(IndexError::PasswordTimeExhausted);
    }
    end_sessions(w, op, id)
}

const fn op_of(change: &UserChange) -> &'static str {
    match change {
        UserChange::Role(_) => "set role",
        UserChange::Enable => "enable user",
        UserChange::Disable => "disable user",
        UserChange::Delete => "delete user",
        UserChange::Password { .. } => "set password",
    }
}

/// Makes the change to an existing user.
fn apply(
    w: &sql::WriteTx<'_>,
    op: &'static str,
    id: UserId,
    change: &UserChange,
    now: UnixMs,
) -> Result<UserChangeOutcome, IndexError> {
    let changed = match change {
        UserChange::Role(role) => w.write(sql::SET_ROLE, [id.get(), role.code()]),
        UserChange::Enable => w.write(sql::ENABLE_USER, [id.get()]),
        UserChange::Disable => w.write(sql::DISABLE_USER, [id.get()]),
        UserChange::Delete => {
            // First, so that it does not depend on `foreign_keys` (ADR 0009 section 2.6).
            end_sessions(w, op, id)?;
            w.write(sql::DELETE_USER, [id.get()])
        }
        UserChange::Password { hash, origin } => {
            set_password(w, op, id, hash, *origin, now)?;
            Ok(1)
        }
    }
    .map_err(IndexError::sqlite(op))?;
    if changed == 0 {
        return Ok(UserChangeOutcome::Same);
    }
    if matches!(change, UserChange::Role(_) | UserChange::Disable) {
        end_sessions(w, op, id)?;
    }
    Ok(UserChangeOutcome::Changed)
}

impl Index {
    /// Creates a user. It takes no active admin away, so it also works when there is none.
    ///
    /// # Errors
    /// [`IndexError::ActorRefused`], [`IndexError::UserNameTaken`], [`IndexError::TooManyUsers`],
    /// [`IndexError::Constraint`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn add_user(&mut self, actor: &Actor, user: &NewUser) -> Result<UserId, IndexError> {
        const OP: &str = "add user";
        sql::write_tx(&mut self.conn, OP, |w| {
            authorise(w, OP, actor, user.now)?;
            if count(w, OP, sql::USER_NAME_EXISTS, [user.name.as_str()])? > 0 {
                return Err(IndexError::UserNameTaken);
            }
            if usize::try_from(count(w, OP, sql::USER_COUNT, [])?).map_or(true, |n| n >= MAX_USERS)
            {
                return Err(IndexError::TooManyUsers { max: MAX_USERS });
            }
            let args = params![
                user.name.as_str(),
                user.role.code(),
                user.password_hash.expose(),
                user.now.as_i64(),
                user.password_origin.must_change()
            ];
            w.write(sql::INSERT_USER, args)
                .map_err(|e| match e.sqlite_error_code() {
                    Some(rusqlite::ErrorCode::ConstraintViolation) => {
                        IndexError::Constraint { op: OP }
                    }
                    _ => IndexError::sqlite(OP)(e),
                })?;
            UserId::new(w.read_conn().last_insert_rowid()).ok_or(IndexError::CorruptAuthRow {
                cause: CorruptRow::InvalidField,
            })
        })
    }

    /// Changes `user` and ends their sessions as [`UserChange`] says, in one transaction. A change
    /// after which no active admin is left, although there was one, is refused unless the command
    /// line allows it.
    ///
    /// # Errors
    /// Nothing was written: [`IndexError::ActorRefused`], [`IndexError::OwnAccount`],
    /// [`IndexError::LastAdmin`], [`IndexError::PasswordTimeExhausted`], [`IndexError::Busy`],
    /// [`IndexError::Sqlite`].
    pub fn change_user(
        &mut self,
        actor: &Actor,
        user: &UserRef,
        change: &UserChange,
        now: UnixMs,
    ) -> Result<UserChangeOutcome, IndexError> {
        let op = op_of(change);
        let mut out = UserChangeOutcome::NotFound;
        sql::write_tx_opt(&mut self.conn, op, |w| {
            let acting = authorise(w, op, actor, now)?;
            let found = match user {
                UserRef::Id(id) => one_user(w, op, sql::USER_BY_ID, [id.get()])?,
                UserRef::Name(name) => one_user(w, op, sql::USER_BY_NAME, [name.as_str()])?,
            };
            let Some(id) = found else {
                return Ok(None);
            };
            if acting == Some(id) {
                return Err(IndexError::OwnAccount);
            }
            let admins_before = count(w, op, sql::ACTIVE_ADMINS, [])?;
            out = apply(w, op, id, change, now)?;
            if admins_before > 0
                && count(w, op, sql::ACTIVE_ADMINS, [])? == 0
                && !matches!(actor, Actor::CommandLine(LastAdmin::MayGo))
            {
                return Err(IndexError::LastAdmin);
            }
            Ok((out == UserChangeOutcome::Changed).then_some(()))
        })?;
        Ok(out)
    }

    /// Sets the own password of the user of `session`, ends all their sessions and stores the new
    /// one, in one transaction. [`InsertOutcome::UserChanged`]: `session` is over or not one of
    /// this user, the user is disabled, or the password was changed since the caller read
    /// `expected_password_changed_at`; nothing was written.
    ///
    /// # Errors
    /// [`IndexError::PasswordTimeExhausted`], [`IndexError::Constraint`] (the new digest exists,
    /// also when it is the one of `session`),
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn change_own_password(
        &mut self,
        session: &SessionDigest,
        new: &OwnPassword,
        now: UnixMs,
    ) -> Result<InsertOutcome, IndexError> {
        const OP: &str = "set own password";
        let id = new.session.user_id;
        let expected = new.expected_password_changed_at;
        let done = sql::write_tx_opt(&mut self.conn, OP, |w| {
            if !is_own_session(w, OP, session, id, Some(expected), now)? {
                return Ok(None);
            }
            if new.session.digest.ct_eq(session) {
                // The old row goes in this transaction, so the insert would not notice; a copied
                // cookie would live on.
                return Err(IndexError::Constraint { op: OP });
            }
            set_password(w, OP, id, &new.hash, PasswordOrigin::Chosen, now)?;
            let inserted = insert_session(w, OP, &new.session, None)?;
            Ok((inserted > 0).then_some(()))
        })?;
        Ok(if done.is_some() {
            InsertOutcome::Inserted
        } else {
            InsertOutcome::UserChanged
        })
    }

    /// Replaces the own preferences of the user `id` and nothing else.
    /// [`ChangeOutcome::NotFound`]: no such user, or `session` is over at `now` or not one of this
    /// user, or the user is disabled.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn set_user_preferences(
        &mut self,
        session: &SessionDigest,
        id: UserId,
        preferences: &UiPreferences,
        now: UnixMs,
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
        let done = sql::write_tx_opt(&mut self.conn, OP, |w| {
            if !is_own_session(w, OP, session, id, None, now)? {
                return Ok(None);
            }
            w.write(sql::SET_PREFERENCES, params![id.get(), doc])
                .map_err(IndexError::sqlite(OP))?;
            Ok(Some(()))
        })?;
        Ok(if done.is_some() {
            ChangeOutcome::Changed
        } else {
            ChangeOutcome::NotFound
        })
    }
}
