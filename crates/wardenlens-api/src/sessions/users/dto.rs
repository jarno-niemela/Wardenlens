//! The bodies of the user routes (ADR 0020 section 4).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wardenlens_core::user::{Role, UserRecord};

/// What a user may do.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RoleDto {
    /// Sees everything and changes only what is their own.
    Viewer,
    /// Changes everything.
    Admin,
}

impl From<RoleDto> for Role {
    fn from(r: RoleDto) -> Self {
        match r {
            RoleDto::Viewer => Self::Viewer,
            RoleDto::Admin => Self::Admin,
        }
    }
}

impl From<Role> for RoleDto {
    fn from(r: Role) -> Self {
        match r {
            Role::Viewer => Self::Viewer,
            Role::Admin => Self::Admin,
        }
    }
}

/// One user, as an admin sees them.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct UserDto {
    pub(super) id: i64,
    pub(super) name: String,
    pub(super) role: RoleDto,
    /// A disabled user cannot log in.
    pub(super) disabled: bool,
    /// Unix milliseconds.
    pub(super) created_at_ms: i64,
    /// The password was generated and the user has not changed it yet.
    pub(super) must_change_password: bool,
    /// Whether the user can log in with a password. Always `true` until there are passkeys.
    pub(super) password_enabled: bool,
    /// How many passkeys the user has. Always 0 until there are any.
    pub(super) passkeys: u32,
    /// How many API keys of the user are active. Always 0 until users have any.
    pub(super) active_keys: u32,
    /// How many logins of the user have not ended.
    pub(super) active_logins: u32,
}

impl UserDto {
    pub(super) fn new(u: &UserRecord, active_logins: u32) -> Self {
        Self {
            id: u.id.get(),
            name: u.name.as_str().to_owned(),
            role: u.role.into(),
            disabled: u.disabled,
            created_at_ms: u.created_at.as_i64(),
            must_change_password: u.must_change_password,
            password_enabled: true,
            passkeys: 0,
            active_keys: 0,
            active_logins,
        }
    }
}

/// Every user, oldest first.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct UserList {
    pub(super) users: Vec<UserDto>,
}

/// A user to add.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewUserRequest {
    /// 1 to 32 of `a-z 0-9 . _ -`, the first a letter or a digit. Spaces around it are ignored, as
    /// at the login; an uppercase letter is refused, so that nobody is surprised by the name.
    pub(super) name: String,
    pub(super) role: RoleDto,
}

/// A generated password. It is shown this once. It has no `Debug`.
#[derive(Serialize, ToSchema)]
pub(crate) struct GeneratedPassword {
    /// Four groups of five characters; the hyphens belong to it. The user must change it at the
    /// next login.
    pub(super) password: String,
}

/// The added user and their password. It has no `Debug`.
#[derive(Serialize, ToSchema)]
pub(crate) struct AddedUser {
    pub(super) user: UserDto,
    /// As in [`GeneratedPassword`]; it is shown this once.
    pub(super) password: String,
}

/// Exactly one change of a user.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UserChangeRequest {
    /// Another role.
    Role(RoleDto),
    /// `true`: the user cannot log in any more; `false`: they can again.
    Disabled(bool),
}

/// What goes with the old password. Both fields are required, so that nothing is silent.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResetRequest {
    /// Whether the user's passkeys go too. There are none yet.
    #[expect(
        dead_code,
        reason = "required, but there is nothing to remove before #884"
    )]
    pub(super) remove_passkeys: bool,
    /// Whether the user's API keys are revoked too. There are none yet.
    #[expect(
        dead_code,
        reason = "required, but there is nothing to revoke before #882"
    )]
    pub(super) revoke_keys: bool,
}

/// A passkey or an API key: something besides the password that lets a user in.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessItem {
    pub(super) name: String,
    /// Unix milliseconds.
    pub(super) created_at_ms: i64,
    /// Unix milliseconds; `null` when it was never used.
    pub(super) last_used_at_ms: Option<i64>,
}

/// What besides the password lets a user in.
#[derive(Debug, Default, Serialize, ToSchema)]
pub(crate) struct UserAccess {
    pub(super) passkeys: Vec<AccessItem>,
    /// The active API keys.
    pub(super) keys: Vec<AccessItem>,
}

/// The caller's API keys.
#[derive(Debug, Default, Serialize, ToSchema)]
pub(crate) struct KeyList {
    pub(super) keys: Vec<AccessItem>,
}

/// The caller's passkeys.
#[derive(Debug, Default, Serialize, ToSchema)]
pub(crate) struct PasskeyList {
    pub(super) passkeys: Vec<AccessItem>,
}
