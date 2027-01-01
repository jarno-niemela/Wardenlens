//! The Users page (task #880, ADR 0020 sections 4 and 5): what a row says, what an action asks before it is done, what the
//! answers of the server mean, and the order of the steps ([`Flow`]).
//!
//! Pure, so the native tests cover the code the browser runs. A generated password is in [`Step::Password`] alone, as a
//! [`Secret`]: it goes with that step.

use crate::api::client::{ApiError, CallFailure};
use crate::api::types::{
    NewUserRequest, ResetRequest, RoleDto, Secret, UserChangeRequest, UserDto,
};
use crate::own_password::{Refusal, wait_text};
use crate::recent::start_text;

/// Element ids and `data-` hooks that the browser tests drive.
pub mod hooks {
    /// The page.
    pub const PAGE: &str = "users-page";
    /// Says that the list is loading or could not be read.
    pub const NOTICE: &str = "users-notice";
    /// Reads the list again after a failure.
    pub const RETRY: &str = "users-retry";
    /// The list. Each item has `data-user`, the name.
    pub const LIST: &str = "users-list";
    /// Says what was done.
    pub const DONE: &str = "users-done";
    /// The form for a new user.
    pub const ADD_FORM: &str = "users-add";
    /// Its name.
    pub const ADD_NAME: &str = "users-add-name";
    /// Its button.
    pub const ADD_SUBMIT: &str = "users-add-submit";
    /// What is wrong with the name (`role="alert"`).
    pub const ADD_ERROR: &str = "users-add-error";
    /// The dialog; `data-step` is [`super::Step::attribute`].
    pub const DIALOG: &str = "users-dialog";
    /// Its heading.
    pub const TITLE: &str = "users-dialog-title";
    /// Goes on.
    pub const CONFIRM: &str = "users-confirm";
    /// Does nothing and closes the dialog.
    pub const CANCEL: &str = "users-cancel";
    /// The password of the admin, asked again.
    pub const PASSWORD: &str = "users-password";
    /// Shows and hides it.
    pub const REVEAL: &str = "users-password-reveal";
    /// Why it was not accepted (`role="alert"`).
    pub const PASSWORD_ERROR: &str = "users-password-error";
    /// The generated password.
    pub const GENERATED: &str = "users-generated";
    /// Copies it.
    pub const COPY: &str = "users-copy";
    /// Says whether it was copied.
    pub const COPIED: &str = "users-copied";
}

/// A user an action is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    /// The id.
    pub id: i64,
    /// The name, for every question.
    pub name: String,
}

/// Something an admin can do on the page. All need a fresh check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Adds a user with a generated password.
    Add {
        /// The name, already checked.
        name: String,
        /// The role.
        role: RoleDto,
    },
    /// Gives another role.
    Role(Who, RoleDto),
    /// The user cannot sign in any more.
    Disable(Who),
    /// The user can sign in again.
    Enable(Who),
    /// Another generated password.
    NewPassword {
        /// The user.
        who: Who,
        /// The user is disabled, so the password alone does not let them in.
        disabled: bool,
        /// Their passkeys go too.
        remove_passkeys: bool,
        /// Their API keys go too.
        revoke_keys: bool,
    },
    /// Removes the user.
    Delete(Who),
}

/// A question before an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// It names the user.
    pub title: String,
    /// What happens.
    pub text: String,
    /// The button that goes on; it says what it does.
    pub confirm: &'static str,
}

impl Action {
    /// The name of the user it is about.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Add { name, .. } => name,
            Self::Role(who, _)
            | Self::Disable(who)
            | Self::Enable(who)
            | Self::NewPassword { who, .. }
            | Self::Delete(who) => &who.name,
        }
    }

    /// What is asked first. Adding and enabling take nothing away, so they are not asked about.
    #[must_use]
    pub fn question(&self) -> Option<Question> {
        let name = self.name();
        let (title, text, confirm) = match self {
            Self::Add { .. } | Self::Enable(_) => return None,
            Self::Role(_, RoleDto::Admin) => (
                format!("Make {name} an admin?"),
                format!(
                    "{name} can then change everything here, also users. {name} has to sign in again."
                ),
                "Make admin",
            ),
            Self::Role(_, RoleDto::Viewer) => (
                format!("Make {name} a viewer?"),
                format!(
                    "{name} can then watch, but not manage users. {name} has to sign in again."
                ),
                "Make viewer",
            ),
            Self::Disable(_) => (
                format!("Disable {name}?"),
                format!(
                    "{name} is signed out everywhere and cannot sign in until you enable the user again."
                ),
                "Disable",
            ),
            Self::NewPassword { .. } => (
                format!("Make a new password for {name}?"),
                format!(
                    "The old password stops working and {name} is signed out everywhere. This cannot be undone."
                ),
                "Make new password",
            ),
            Self::Delete(_) => (
                format!("Delete {name}?"),
                format!(
                    "{name} is signed out everywhere and removed with their settings. Recordings stay. This cannot be undone."
                ),
                "Delete",
            ),
        };
        Some(Question {
            title,
            text,
            confirm,
        })
    }

    /// Why the password is asked: `to ...`.
    #[must_use]
    pub fn purpose(&self) -> String {
        let name = self.name();
        match self {
            Self::Add { .. } => format!("to add {name}"),
            Self::Role(_, RoleDto::Admin) => format!("to make {name} an admin"),
            Self::Role(_, RoleDto::Viewer) => format!("to make {name} a viewer"),
            Self::Disable(_) => format!("to disable {name}"),
            Self::Enable(_) => format!("to enable {name}"),
            Self::NewPassword { .. } => format!("to make a new password for {name}"),
            Self::Delete(_) => format!("to delete {name}"),
        }
    }

    /// What the page says when it is done. A generated password says more itself.
    #[must_use]
    pub fn done(&self) -> String {
        let name = self.name();
        match self {
            Self::Add { .. } => format!("{name} is added."),
            Self::Role(_, RoleDto::Admin) => format!("{name} is an admin now."),
            Self::Role(_, RoleDto::Viewer) => format!("{name} is a viewer now."),
            Self::Disable(_) => format!("{name} is disabled."),
            Self::Enable(_) => format!("{name} can sign in again."),
            Self::NewPassword { .. } => format!("{name} has a new password."),
            Self::Delete(_) => format!("{name} is deleted."),
        }
    }

    /// The request that does it.
    #[must_use]
    pub fn request(&self) -> Call {
        let change = |role, disabled| UserChangeRequest { role, disabled };
        match self {
            Self::Add { name, role } => Call::Add(NewUserRequest {
                name: name.clone(),
                role: *role,
            }),
            Self::Role(who, role) => Call::Change(who.id, change(Some(*role), None)),
            Self::Disable(who) => Call::Change(who.id, change(None, Some(true))),
            Self::Enable(who) => Call::Change(who.id, change(None, Some(false))),
            Self::NewPassword {
                who,
                remove_passkeys,
                revoke_keys,
                ..
            } => Call::Reset(
                who.id,
                ResetRequest {
                    remove_passkeys: *remove_passkeys,
                    revoke_keys: *revoke_keys,
                },
            ),
            Self::Delete(who) => Call::Delete(who.id),
        }
    }
}

/// The request of an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// `POST /users`.
    Add(NewUserRequest),
    /// `PATCH /users/{id}`.
    Change(i64, UserChangeRequest),
    /// `POST /users/{id}/password`.
    Reset(i64, ResetRequest),
    /// `DELETE /users/{id}`.
    Delete(i64),
}

/// Why an action was not done, or that nobody knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The last check of the password is too old.
    CheckTooOld,
    /// The session ended: the login shows.
    SessionEnded,
    /// The server said no; the text says why. `stale`: the list may be older than the answer.
    Refused {
        /// What to show.
        text: String,
        /// Whether the list has to be read again.
        stale: bool,
    },
    /// No answer, or `503`: it may have been done. The list says more, so it is read again.
    Unknown(String),
}

impl Failure {
    /// Reads the answer to `action`.
    #[must_use]
    pub fn of(action: &Action, failure: &CallFailure) -> Self {
        let name = action.name();
        let (text, stale) = match (&failure.error, failure.code.as_deref()) {
            (ApiError::Unauthenticated, _) => return Self::SessionEnded,
            (ApiError::Status(403), Some("fresh_check_required")) => return Self::CheckTooOld,
            (ApiError::Status(403), Some("forbidden")) => {
                ("Only an admin can do this.".to_owned(), false)
            }
            (ApiError::Status(404), _) => (format!("There is no user {name} any more."), true),
            (ApiError::Status(409), Some("own_account")) => (
                "You cannot do this to your own account. Another admin can.".to_owned(),
                true,
            ),
            (ApiError::Status(409), Some("last_admin")) => (
                format!("{name} is the only admin. Make another user an admin first."),
                true,
            ),
            (ApiError::Status(409), Some("name_taken")) => (
                format!("There is already a user {name}. Choose another name."),
                true,
            ),
            (ApiError::Status(409), Some("user_limit")) => (
                "There are too many users. Delete one that is not needed first.".to_owned(),
                true,
            ),
            (ApiError::Status(422), _) => (NameProblem::Characters.message().to_owned(), false),
            (ApiError::Status(429), _) => (
                wait_text(failure.retry_after).replace("wrong passwords", "changes"),
                false,
            ),
            _ => match Refusal::of(failure) {
                Refusal::Unsure => return Self::Unknown(unsure(action)),
                other => (other.message().unwrap_or_default(), false),
            },
        };
        Self::Refused { text, stale }
    }
}

/// The answer to `action` did not arrive, so it may have been done.
fn unsure(action: &Action) -> String {
    let name = action.name();
    let text = "The server did not answer in time. It may be done all the same: look at the list.";
    match action {
        Action::Add { .. } => format!(
            "{text} If {name} is there, use \u{201c}New password\u{201d} to get a password for the user."
        ),
        Action::NewPassword { .. } => format!(
            "{text} The old password of {name} may have stopped working: make another new one."
        ),
        _ => text.to_owned(),
    }
}

/// Where the page is with an action.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Step {
    /// Nothing is going on; the buttons of the page work only now.
    #[default]
    Idle,
    /// The question.
    Asking(Action),
    /// The password is asked, with what was wrong with the last one.
    Confirming(Action, Option<String>),
    /// The password is being checked.
    Checking(Action),
    /// The action is on its way: it cannot be stopped.
    Working(Action),
    /// A generated password is shown, once.
    Password {
        /// Whose it is.
        name: String,
        /// The user is disabled.
        disabled: bool,
        /// The password.
        password: Secret,
    },
    /// The action was not done.
    Failed(String),
    /// Nobody knows whether it was done.
    Unknown(String),
}

impl Step {
    /// The value of `data-step` of the dialog.
    #[must_use]
    pub const fn attribute(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Asking(_) => "asking",
            Self::Confirming(..) => "confirming",
            Self::Checking(_) => "checking",
            Self::Working(_) => "working",
            Self::Password { .. } => "password",
            Self::Failed(_) => "failed",
            Self::Unknown(_) => "unknown",
        }
    }

    /// Whether Escape closes the dialog. Not while the action is on its way, and not a password that nobody can see again.
    #[must_use]
    pub const fn can_be_dismissed(&self) -> bool {
        !matches!(self, Self::Working(_) | Self::Password { .. })
    }
}

/// An action that has to be sent now, once.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Job {
    /// Goes back with the answer.
    pub ticket: u64,
    /// What to send.
    pub action: Action,
}

/// How long after an unknown end the list is read once more, milliseconds.
pub const LIST_AGAIN_MS: i32 = 6_000;

/// Numbers the reads of the list. The answers may come in another order than the requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Reads(u64);

impl Reads {
    /// The number of a read that begins now.
    pub fn begin(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }

    /// Whether no later read began than `number`. An older answer is dropped.
    #[must_use]
    pub const fn is_newest(self, number: u64) -> bool {
        self.0 == number
    }
}

/// What a finished action asks of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct After {
    /// Read the list again.
    pub reload: bool,
    /// And once more after [`LIST_AGAIN_MS`]: what was asked for may be done late.
    pub reload_later: bool,
    /// The token of the last check is of no use any more.
    pub forget_check: bool,
}

/// The steps of one action at a time. Every request carries a ticket, and an answer with another ticket than the present one
/// changes nothing: so a cancelled check does not go on with the action, and no action is sent twice.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Flow {
    /// Where it is.
    pub step: Step,
    /// What was done last.
    pub done: Option<String>,
    ticket: u64,
}

impl Flow {
    /// The person chose `action`; `checked`: the page has the token of a check. Nothing happens while another action goes on.
    pub fn begin(&mut self, action: Action, checked: bool) -> Option<Job> {
        if self.step != Step::Idle {
            return None;
        }
        self.done = None;
        if action.question().is_some() {
            self.step = Step::Asking(action);
            return None;
        }
        self.go(action, checked)
    }

    /// The question was answered with yes. `choose` completes the action (what else goes with the old password).
    pub fn confirm(&mut self, checked: bool, choose: impl FnOnce(&mut Action)) -> Option<Job> {
        let Step::Asking(action) = &self.step else {
            return None;
        };
        let mut action = action.clone();
        choose(&mut action);
        self.go(action, checked)
    }

    fn go(&mut self, action: Action, checked: bool) -> Option<Job> {
        if checked {
            return Some(self.work(action));
        }
        self.step = Step::Confirming(action, None);
        None
    }

    fn work(&mut self, action: Action) -> Job {
        self.step = Step::Working(action.clone());
        Job {
            ticket: self.next_ticket(),
            action,
        }
    }

    fn next_ticket(&mut self) -> u64 {
        self.ticket = self.ticket.wrapping_add(1);
        self.ticket
    }

    /// The password was entered: the ticket of its check.
    pub fn check(&mut self) -> Option<u64> {
        let Step::Confirming(action, _) = &self.step else {
            return None;
        };
        self.step = Step::Checking(action.clone());
        Some(self.next_ticket())
    }

    /// The answer to the check `ticket`: the action goes on, or the form says why not.
    pub fn checked(&mut self, ticket: u64, answer: Result<(), Refusal>) -> Option<Job> {
        let Step::Checking(action) = &self.step else {
            return None;
        };
        if ticket != self.ticket {
            return None;
        }
        let action = action.clone();
        match answer {
            Ok(()) => Some(self.work(action)),
            Err(refusal) => {
                self.step = match refusal.message() {
                    Some(text) => Step::Confirming(action, Some(text)),
                    None => Step::Idle,
                };
                None
            }
        }
    }

    /// The person does not want it. An action that is on its way goes on, and a generated password stays until
    /// [`Self::close`].
    pub fn cancel(&mut self) {
        if self.step.can_be_dismissed() {
            self.next_ticket();
            self.step = Step::Idle;
        }
    }

    /// The person has the generated password, or leaves the page: it is gone.
    pub fn close(&mut self) {
        if !matches!(self.step, Step::Working(_)) {
            self.next_ticket();
            self.step = Step::Idle;
        }
    }

    /// The answer to the job `ticket`: a generated password when it made one, or why it was not done.
    pub fn finished(&mut self, ticket: u64, answer: Result<Option<Secret>, Failure>) -> After {
        let Step::Working(action) = &self.step else {
            return After::default();
        };
        if ticket != self.ticket {
            return After::default();
        }
        let action = action.clone();
        let (step, after) = match answer {
            Ok(password) => {
                self.done = Some(action.done());
                let name = action.name().to_owned();
                let disabled = matches!(action, Action::NewPassword { disabled: true, .. });
                let step = password.map_or(Step::Idle, |password| Step::Password {
                    name,
                    disabled,
                    password,
                });
                (step, (true, false))
            }
            Err(Failure::CheckTooOld) => (Step::Confirming(action, None), (false, true)),
            Err(Failure::SessionEnded) => (Step::Idle, (false, false)),
            Err(Failure::Refused { text, stale }) => (Step::Failed(text), (stale, false)),
            Err(Failure::Unknown(text)) => (Step::Unknown(text), (true, false)),
        };
        let reload_later = matches!(step, Step::Unknown(_));
        self.step = step;
        After {
            reload: after.0,
            reload_later,
            forget_check: after.1,
        }
    }
}

/// What the dialog of the generated password of `name` says.
#[must_use]
pub fn password_text(name: &str, disabled: bool) -> String {
    let next = if disabled {
        format!(
            "{name} is disabled: they can sign in only once you enable them again, and then choose another one."
        )
    } else {
        format!("{name} chooses another one at the next sign-in.")
    };
    format!(
        "Copy it now or write it down, and give it to {name}. It is shown only this once. {next}"
    )
}

/// What is wrong with the name of a new user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameProblem {
    /// No name.
    Empty,
    /// More than [`MAX_NAME`] characters.
    TooLong,
    /// An uppercase letter.
    Uppercase,
    /// Another character that a name cannot have, or not at the start.
    Characters,
}

/// The most characters of a name; the server has the same rules (ADR 0009 section 2.2).
pub const MAX_NAME: usize = 32;

impl NameProblem {
    /// What the form says.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Empty => "Enter a name.",
            Self::TooLong => "The name is too long. Use at most 32 characters.",
            Self::Uppercase => "Use small letters only.",
            Self::Characters => {
                "Use only the letters a to z, digits, dots, hyphens and underscores, and begin with a letter or a digit."
            }
        }
    }
}

/// The name of a new user without the spaces around it.
///
/// # Errors
/// The first [`NameProblem`].
pub fn new_name(typed: &str) -> Result<String, NameProblem> {
    let name = typed.trim();
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name.len() > MAX_NAME {
        return Err(NameProblem::TooLong);
    }
    if name.chars().any(char::is_uppercase) {
        return Err(NameProblem::Uppercase);
    }
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !name.starts_with(plain)
        || !name
            .chars()
            .all(|c| plain(c) || matches!(c, '.' | '_' | '-'))
    {
        return Err(NameProblem::Characters);
    }
    Ok(name.to_owned())
}

/// A user in the list, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Who.
    pub who: Who,
    /// The role.
    pub role: RoleDto,
    /// Cannot sign in.
    pub disabled: bool,
    /// The lines under the name: label and value.
    pub facts: Vec<(&'static str, String)>,
    /// Why the actions are not offered: the own account.
    pub own: Option<&'static str>,
}

/// The word for a role.
#[must_use]
pub const fn role_text(role: RoleDto) -> &'static str {
    match role {
        RoleDto::Viewer => "Viewer",
        RoleDto::Admin => "Admin",
    }
}

/// The rows of the list, for the admin `me`.
#[must_use]
pub fn rows(users: Vec<UserDto>, me: &str) -> Vec<Row> {
    let active_admins = users
        .iter()
        .filter(|u| u.role == RoleDto::Admin && !u.disabled)
        .count();
    users
        .into_iter()
        .map(|user| {
            let own = (user.name == me).then_some(if active_admins > 1 {
                "This is you. Another admin can change your role, disable or delete you."
            } else {
                "This is you, and you are the only admin. To change your role or to leave, make another user an admin first; \
                 that admin can then do it."
            });
            Row {
                facts: facts(&user),
                role: user.role,
                disabled: user.disabled,
                own,
                who: Who {
                    id: user.id,
                    name: user.name,
                },
            }
        })
        .collect()
}

fn facts(user: &UserDto) -> Vec<(&'static str, String)> {
    let mut facts = vec![("Role", role_text(user.role).to_owned())];
    if user.disabled {
        facts.push(("Sign-in", "Disabled: cannot sign in".to_owned()));
    } else {
        let logins = match user.active_logins {
            0 => "Not signed in anywhere".to_owned(),
            1 => "Signed in on 1 device".to_owned(),
            n => format!("Signed in on {n} devices"),
        };
        facts.push(("Sign-in", logins));
    }
    if user.must_change_password {
        facts.push((
            "Password",
            "Made for the user, who chooses their own at the next sign-in".to_owned(),
        ));
    }
    if !user.password_enabled {
        facts.push(("Password", "Switched off".to_owned()));
    }
    for (label, n) in [("Passkeys", user.passkeys), ("API keys", user.active_keys)] {
        if n > 0 {
            facts.push((label, n.to_string()));
        }
    }
    facts.push(("Added", start_text(user.created_at_ms)));
    facts
}

#[cfg(test)]
#[path = "users_tests.rs"]
mod tests;
