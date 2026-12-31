//! What the user routes do, between a request and the store.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use secrecy::{ExposeSecret as _, SecretString};
use serde::de::DeserializeOwned;
use wardenlens_core::auth_store::{AddUserError, AuthStoreError, NewUser, SessionStore};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserId, UserRecord, Username};
use wardenlens_core::user_change::{
    Actor, PasswordOrigin, UserChange, UserChangeError, UserChangeOutcome, UserRef,
};

use super::super::{
    Authed, MAX_CHANGE_BODY, Refusal, SessionService, SessionUsers, is_json, parse_object,
    read_failure, unauthorized, unavailable,
};
use super::dto::{
    AddedUser, GeneratedPassword, NewUserRequest, ResetRequest, UserChangeRequest, UserDto,
    UserList,
};
use crate::auth::session_of;
use crate::error::{coded_response, error_response};
use crate::password::generate_password;

pub(super) fn not_found() -> Response {
    error_response(StatusCode::NOT_FOUND)
}

/// A bounded JSON object of the right shape, or `415`, `413` or `400`.
async fn body_of<T: DeserializeOwned>(req: Request) -> Result<T, Refusal> {
    if !is_json(req.headers()) {
        return Err(Box::new(error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE)));
    }
    let bytes = to_bytes(req.into_body(), MAX_CHANGE_BODY)
        .await
        .map_err(|e| Box::new(error_response(read_failure(&e))))?;
    parse_object(&bytes).ok_or_else(|| Box::new(error_response(StatusCode::BAD_REQUEST)))
}

pub(super) fn store_failed(e: AuthStoreError) -> Response {
    tracing::error!(cause = %e, "the store of users failed");
    unavailable()
}

fn conflict(code: &'static str) -> Response {
    coded_response(StatusCode::CONFLICT, code)
}

fn add_refused(e: AddUserError) -> Response {
    match e {
        AddUserError::ActorRefused => unauthorized(),
        AddUserError::NameTaken => conflict("name_taken"),
        AddUserError::Full => conflict("user_limit"),
        AddUserError::Store(e) => store_failed(e),
    }
}

fn change_refused(e: UserChangeError) -> Response {
    match e {
        UserChangeError::ActorRefused => unauthorized(),
        UserChangeError::OwnAccount => conflict("own_account"),
        UserChangeError::LastAdmin => conflict("last_admin"),
        UserChangeError::Store(e) => store_failed(e),
    }
}

/// The word of a change in the log.
const fn word(change: &UserChange) -> &'static str {
    match change {
        UserChange::Role(Role::Admin) => "role admin",
        UserChange::Role(Role::Viewer) => "role viewer",
        UserChange::Enable => "enabled",
        UserChange::Disable => "disabled",
        UserChange::Delete => "deleted",
        UserChange::Password { .. } => "new password",
    }
}

impl<U, S> SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    fn now_ms(&self) -> Result<UnixMs, Refusal> {
        UnixMs::new(self.now().as_unix_millis()).map_err(|_| Box::new(unavailable()))
    }

    /// A generated password and its hash, made in the hash queue of the logins.
    async fn new_password(&self) -> Result<(SecretString, PasswordHash), Refusal> {
        let refused = || Box::new(unavailable());
        let units = self.codec.units_for(None);
        let permit = self.acquire_units(units).await.ok_or_else(refused)?;
        let codec = Arc::clone(&self.codec);
        let made = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let password = generate_password()?;
            let hash = codec.hash(&password)?;
            Ok::<_, crate::password::PasswordError>((password, hash))
        });
        match made.await {
            Ok(Ok(made)) => Ok(made),
            Ok(Err(e)) => {
                tracing::error!(cause = %e, "no password could be generated");
                Err(refused())
            }
            Err(_) => Err(refused()),
        }
    }

    /// The logins that have not ended, by user.
    async fn logins(&self) -> Result<HashMap<UserId, u32>, Refusal> {
        let now = self.now_ms()?;
        let counts = self.sessions.count_active(now).await;
        Ok(counts
            .map_err(|e| Box::new(store_failed(e)))?
            .into_iter()
            .collect())
    }

    /// Makes a change in the name of the session of `by`. A task of its own makes it and writes the
    /// line of the log, so a client that goes away in the middle does not cost the line.
    pub(super) async fn apply(
        self: &Arc<Self>,
        by: &Authed,
        id: UserId,
        change: UserChange,
    ) -> Result<UserChangeOutcome, Refusal> {
        let actor = Actor::Session(by.session.digest.clone());
        let (by, now) = (by.user.id.get(), self.now_ms()?);
        let svc = Arc::clone(self);
        let done = tokio::spawn(async move {
            let user = UserRef::Id(id);
            let done = svc.users.change(&actor, &user, &change, now).await;
            if matches!(done, Ok(UserChangeOutcome::Changed)) {
                let (user, change) = (id.get(), word(&change));
                tracing::info!(by, user, change, "user changed");
            }
            done
        });
        let done = done.await.map_err(|_| Box::new(unavailable()))?;
        match done.map_err(|e| Box::new(change_refused(e)))? {
            UserChangeOutcome::NotFound => Err(Box::new(not_found())),
            made => Ok(made),
        }
    }

    pub(super) async fn list(&self) -> Result<UserList, Refusal> {
        let users = self
            .users
            .list_authenticated()
            .await
            .map_err(|e| Box::new(store_failed(e)))?;
        let logins = self.logins().await?;
        let dto = |u: &UserRecord| UserDto::new(u, logins.get(&u.id).copied().unwrap_or(0));
        Ok(UserList {
            users: users.iter().map(dto).collect(),
        })
    }

    /// Adds a user; in a task of its own like [`Self::apply`].
    pub(super) async fn add(self: &Arc<Self>, req: Request) -> Result<AddedUser, Refusal> {
        let by = session_of(&req)?;
        let body: NewUserRequest = body_of(req).await?;
        let name = Username::parse(body.name.trim()).map_err(|_| {
            let status = StatusCode::UNPROCESSABLE_ENTITY;
            Box::new(coded_response(status, "invalid_name"))
        })?;
        let (password, password_hash) = self.new_password().await?;
        let user = NewUser {
            name,
            role: body.role.into(),
            password_hash,
            password_origin: PasswordOrigin::Generated,
            now: self.now_ms()?,
        };
        let (actor, by) = (Actor::Session(by.session.digest), by.user.id.get());
        let (svc, new) = (Arc::clone(self), user.clone());
        let added = tokio::spawn(async move {
            let added = svc.users.add(&actor, &new).await;
            if let Ok(id) = &added {
                let (user, role) = (id.get(), new.role.as_str());
                tracing::info!(by, user, role, "user added");
            }
            added
        });
        let added = added.await.map_err(|_| Box::new(unavailable()))?;
        let id = added.map_err(|e| Box::new(add_refused(e)))?;
        Ok(AddedUser {
            user: UserDto {
                id: id.get(),
                name: user.name.as_str().to_owned(),
                role: body.role,
                disabled: false,
                created_at_ms: user.now.as_i64(),
                must_change_password: user.password_origin.must_change(),
                password_enabled: true,
                passkeys: 0,
                active_keys: 0,
                active_logins: 0,
            },
            password: password.expose_secret().to_owned(),
        })
    }

    pub(super) async fn reset(
        self: &Arc<Self>,
        id: UserId,
        req: Request,
    ) -> Result<GeneratedPassword, Refusal> {
        let by = session_of(&req)?;
        // Users have neither passkeys nor keys yet, so whatever the admin chose is done.
        let _: ResetRequest = body_of(req).await?;
        let (password, hash) = self.new_password().await?;
        let origin = PasswordOrigin::Generated;
        self.apply(&by, id, UserChange::Password { hash, origin })
            .await?;
        Ok(GeneratedPassword {
            password: password.expose_secret().to_owned(),
        })
    }

    pub(super) async fn change(
        self: &Arc<Self>,
        id: UserId,
        req: Request,
    ) -> Result<UserDto, Refusal> {
        let by = session_of(&req)?;
        let change = match body_of(req).await? {
            UserChangeRequest::Role(role) => UserChange::Role(role.into()),
            UserChangeRequest::Disabled(true) => UserChange::Disable,
            UserChangeRequest::Disabled(false) => UserChange::Enable,
        };
        // Everything that can fail is read before the change, so that a change that was made is never
        // answered as if it was not.
        let user = self.users.find(id).await;
        let user = user.map_err(|e| Box::new(store_failed(e)))?;
        let logins = self.logins().await?.get(&id).copied().unwrap_or(0);
        let made = self.apply(&by, id, change.clone()).await?;
        // `apply` refuses an unknown user, after it looked at who asks.
        let mut user = user.ok_or_else(|| Box::new(not_found()))?;
        let mut ended = made == UserChangeOutcome::Changed;
        match change {
            UserChange::Role(role) => user.role = role,
            UserChange::Disable => user.disabled = true,
            // It ends no login.
            UserChange::Enable => (user.disabled, ended) = (false, false),
            UserChange::Delete | UserChange::Password { .. } => {}
        }
        Ok(UserDto::new(&user, if ended { 0 } else { logins }))
    }
}
