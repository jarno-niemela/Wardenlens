//! `wardenlens user add|list|passwd|disable|enable|delete|role` (#294 and #923, ADR 0009 section
//! 2.6, ADR 0020 section 4): the web UI users in the index at `database.path`. It is the way back in
//! when no admin can log in, so it works without one.
//!
//! * Passwords never come from argv (there is no such argument). On a terminal the password is
//!   asked for twice without echo and the two must match; otherwise it is one line of stdin, of
//!   which exactly one trailing `\n` or `\r\n` is removed. The rules of ADR 0009 section 2.3
//!   (`wardenlens_core::user::check_password`) are checked before anything is hashed. The bytes
//!   are held in a zeroising buffer and leave it only as a [`SecretString`]; nothing here formats
//!   a password into an output or an error (SEC-5, SEC-6).
//! * The hash is `wardenlens_api::hash_new_password`: the codec and the current cost a login
//!   verifies at, so a user made here can log in and is not rehashed.
//! * `passwd`, `disable`, `delete` and a `role` that changes the role delete the user's sessions in
//!   the same transaction (the index does it). `passwd` also clears "must change the password"; a running service sees the change within its
//!   cache refresh (ADR 0009 section 7).
//! * `disable`, `delete` and `role` refuse to take away the last active admin without `--force`.
//! * `list` prints name, role, disabled and created time, never a hash.
//!
//! Exit codes: 0 success; 1 an unknown user or an invalid config; 2 anything else (the index, the
//! input or the clock could not be used, the user limit); 3 the user already exists; 4 an invalid
//! user name or password, including a prompt that was not repeated identically; 5 the last active admin
//! would be gone.

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use secrecy::SecretString;
use wardenlens_api::{PasswordError, hash_new_password};
use wardenlens_core::auth_store::NewUser;
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{
    InvalidPassword, InvalidUsername, MAX_PASSWORD_LEN, Role, UserRecord, Username, check_password,
};
use wardenlens_core::user_change::{
    Actor, LastAdmin, PasswordOrigin, UserChange, UserChangeOutcome, UserRef,
};
use wardenlens_index::{Index, IndexError};
use zeroize::Zeroizing;

use super::{Context, report_error};
use crate::args::UserCommand;
use crate::config_file::{ConfigFileError, load, resolve_path};
use crate::terminal::{StdTerminal, Terminal, strip_line_end};

/// Room for the longest password and a `\r\n`.
const PIPED_LIMIT: usize = MAX_PASSWORD_LEN + 2;

/// Why a user command failed. No variant holds a password or a hash.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UserError {
    /// The config could not be used.
    #[error(transparent)]
    Config(#[from] ConfigFileError),
    /// The user name was refused.
    #[error("invalid user name")]
    Name(#[source] InvalidUsername),
    /// The password breaks a rule of ADR 0009 section 2.3.
    #[error("invalid password")]
    Password(#[source] InvalidPassword),
    /// The password is not valid UTF-8.
    #[error("invalid password: it is not valid UTF-8")]
    NotUtf8,
    /// The password input has more than one line.
    #[error("invalid password: it must be one line")]
    MoreThanOneLine,
    /// The two prompts differ.
    #[error("invalid password: the two entries differ")]
    Mismatch,
    /// Nothing could be read from the prompt or stdin.
    #[error("the password could not be read from the prompt or stdin")]
    ReadPassword(#[source] io::Error),
    /// Hashing failed.
    #[error("the password could not be hashed")]
    Hash(#[source] PasswordError),
    /// A user with this name exists.
    #[error("user {name} already exists")]
    Duplicate { name: String },
    /// No user has this name.
    #[error("no user named {name}")]
    NotFound { name: String },
    /// The change would take away the last active admin.
    #[error(
        "{name} is the last active admin; nothing was changed; make another admin first, or repeat it with --force"
    )]
    LastAdmin { name: String },
    /// The index holds the most users it accepts.
    #[error("the user limit of {max} is reached")]
    Full { max: usize },
    /// The index refused.
    #[error("the user store cannot be used")]
    Index(#[source] IndexError),
    /// The clock is outside 2000 to 2099.
    #[error("the system clock is outside the supported range")]
    Clock,
    /// Writing to stdout failed.
    #[error("cannot write to stdout")]
    Output(#[source] io::Error),
}

impl UserError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Config(e) => e.exit_code(),
            Self::NotFound { .. } => 1,
            Self::Duplicate { .. } => 3,
            Self::Name(_)
            | Self::Password(_)
            | Self::NotUtf8
            | Self::MoreThanOneLine
            | Self::Mismatch => 4,
            Self::LastAdmin { .. } => 5,
            Self::ReadPassword(_)
            | Self::Hash(_)
            | Self::Full { .. }
            | Self::Index(_)
            | Self::Clock
            | Self::Output(_) => 2,
        }
    }

    fn from_add(e: IndexError) -> Self {
        match e {
            IndexError::TooManyUsers { max } => Self::Full { max },
            other => Self::Index(other),
        }
    }
}

pub(crate) fn execute(cmd: &UserCommand, ctx: &Context<'_>) -> ExitCode {
    let mut term = StdTerminal::new();
    match run(cmd, ctx, &mut term) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            report_error(&e, ctx.log_format);
            ExitCode::from(e.exit_code())
        }
    }
}

/// What the arguments asked for, names validated; nothing is read or opened to make it.
enum Request {
    Add(Username, Role),
    List,
    Passwd(Username),
    Change(Username, UserChange, LastAdmin),
}

/// A [`Request`] with the password it needs, if any.
enum Parsed {
    Add(Username, Role, SecretString),
    List,
    Passwd(Username, SecretString),
    Change(Username, UserChange, LastAdmin),
}

fn name(s: &str) -> Result<Username, UserError> {
    Username::parse(s).map_err(UserError::Name)
}

fn request(cmd: &UserCommand) -> Result<Request, UserError> {
    let last_admin = |force: bool| {
        if force {
            LastAdmin::MayGo
        } else {
            LastAdmin::Keep
        }
    };
    Ok(match cmd {
        UserCommand::Add { name: n, role } => Request::Add(name(n)?, *role),
        UserCommand::List => Request::List,
        UserCommand::Passwd { name: n } => Request::Passwd(name(n)?),
        UserCommand::Disable { name: n, force } => {
            Request::Change(name(n)?, UserChange::Disable, last_admin(*force))
        }
        UserCommand::Enable { name: n } => {
            Request::Change(name(n)?, UserChange::Enable, LastAdmin::Keep)
        }
        UserCommand::Delete { name: n, force } => {
            Request::Change(name(n)?, UserChange::Delete, last_admin(*force))
        }
        UserCommand::Role {
            name: n,
            role,
            force,
        } => Request::Change(name(n)?, UserChange::Role(*role), last_admin(*force)),
    })
}

fn run(cmd: &UserCommand, ctx: &Context<'_>, term: &mut impl Terminal) -> Result<(), UserError> {
    // Order: the arguments, then the config, then the password, then the index. A bad argument
    // or an unusable config costs the operator no prompt, and nothing is opened or changed
    // before the password has passed its rules.
    let request = request(cmd)?;
    let config = load(&resolve_path(ctx.config_flag, ctx.env)?)?;
    let parsed = match request {
        Request::Add(n, role) => {
            let pw = read_password(term, &n)?;
            Parsed::Add(n, role, pw)
        }
        Request::Passwd(n) => {
            let pw = read_password(term, &n)?;
            Parsed::Passwd(n, pw)
        }
        Request::List => Parsed::List,
        Request::Change(n, change, last_admin) => Parsed::Change(n, change, last_admin),
    };
    let mut index = Index::open(config.database_path()).map_err(UserError::Index)?;
    apply(&mut index, parsed, now()?, term)
}

fn apply(
    index: &mut Index,
    parsed: Parsed,
    now: UnixMs,
    term: &mut impl Terminal,
) -> Result<(), UserError> {
    match parsed {
        Parsed::Add(n, role, pw) => {
            let password_hash = hash_new_password(&pw).map_err(UserError::Hash)?;
            let new = NewUser {
                name: n.clone(),
                role,
                password_hash,
                password_origin: PasswordOrigin::Chosen,
                now,
            };
            match index.add_user(&Actor::CommandLine(LastAdmin::Keep), &new) {
                Ok(_) => notice(term, &format!("created {role} user {n}")),
                Err(IndexError::UserNameTaken) => {
                    return Err(UserError::Duplicate {
                        name: n.as_str().to_owned(),
                    });
                }
                Err(e) => return Err(UserError::from_add(e)),
            }
        }
        Parsed::List => {
            let users = index.list_users().map_err(UserError::Index)?;
            print_table(&users, term.out()).map_err(UserError::Output)?;
        }
        Parsed::Passwd(n, pw) => {
            let new = UserChange::Password {
                hash: hash_new_password(&pw).map_err(UserError::Hash)?,
                origin: PasswordOrigin::Chosen,
            };
            change(index, &n, &new, LastAdmin::Keep, now, term)?;
        }
        Parsed::Change(n, new, last_admin) => change(index, &n, &new, last_admin, now, term)?,
    }
    Ok(())
}

/// Makes the change and says what it did.
fn change(
    index: &mut Index,
    n: &Username,
    change: &UserChange,
    last_admin: LastAdmin,
    now: UnixMs,
    term: &mut impl Terminal,
) -> Result<(), UserError> {
    let actor = Actor::CommandLine(last_admin);
    let done = index
        .change_user(&actor, &UserRef::Name(n.clone()), change, now)
        .map_err(|e| match e {
            IndexError::LastAdmin => UserError::LastAdmin {
                name: n.as_str().to_owned(),
            },
            other => UserError::Index(other),
        })?;
    let is_same = match done {
        UserChangeOutcome::NotFound => {
            return Err(UserError::NotFound {
                name: n.as_str().to_owned(),
            });
        }
        UserChangeOutcome::Same => true,
        UserChangeOutcome::Changed => false,
    };
    let text = match change {
        UserChange::Password { .. } => {
            format!("changed the password of {n} and ended its sessions")
        }
        UserChange::Disable => format!("disabled {n} and ended its sessions"),
        UserChange::Enable if is_same => format!("{n} is not disabled; nothing changed"),
        UserChange::Enable => format!("enabled {n}"),
        UserChange::Delete => format!("deleted {n}"),
        UserChange::Role(role) if is_same => format!("{n} already is {role}; nothing changed"),
        UserChange::Role(role) => format!("{n} is now {role}; ended its sessions"),
    };
    notice(term, &text);
    Ok(())
}

/// A confirmation on stderr. The change is already committed, so a failing stderr must not turn
/// it into a failure exit.
fn notice(term: &mut impl Terminal, message: &str) {
    let _ = writeln!(term.err(), "{message}");
}

fn now() -> Result<UnixMs, UserError> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .ok_or(UserError::Clock)?;
    UnixMs::new(ms).map_err(|_| UserError::Clock)
}

fn read_error(e: io::Error) -> UserError {
    if e.kind() == io::ErrorKind::InvalidData {
        // The terminal and the pipe both say "too long" this way, and the rule is the same.
        UserError::Password(InvalidPassword::TooLong)
    } else {
        UserError::ReadPassword(e)
    }
}

/// Reads and checks a new password: asked twice on a terminal, else one line of stdin.
fn read_password(term: &mut impl Terminal, user: &Username) -> Result<SecretString, UserError> {
    let raw: Zeroizing<Vec<u8>> = if term.stdin_is_tty() {
        let first = term.prompt_secret("password").map_err(read_error)?;
        let again = term.prompt_secret("repeat password").map_err(read_error)?;
        if *first != *again {
            return Err(UserError::Mismatch);
        }
        first
    } else {
        term.read_piped(PIPED_LIMIT).map_err(read_error)?
    };
    let line = if term.stdin_is_tty() {
        &raw[..]
    } else {
        strip_line_end(&raw)
    };
    if line.contains(&b'\n') {
        return Err(UserError::MoreThanOneLine);
    }
    let text = std::str::from_utf8(line).map_err(|_| UserError::NotUtf8)?;
    check_password(user, text).map_err(UserError::Password)?;
    Ok(SecretString::from(text.to_owned()))
}

fn print_table(users: &[UserRecord], out: &mut dyn Write) -> io::Result<()> {
    writeln!(out, "name\trole\tdisabled\tcreated")?;
    for u in users {
        writeln!(
            out,
            "{}\t{}\t{}\t{}",
            u.name,
            u.role,
            if u.disabled { "yes" } else { "no" },
            u.created_at.to_utc_text()
        )?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret as _;

    use super::*;
    use crate::terminal::testing::Scripted;

    fn alice() -> Username {
        Username::parse("alice").unwrap()
    }

    fn typed(mut term: Scripted) -> Result<String, UserError> {
        read_password(&mut term, &alice()).map(|s| s.expose_secret().to_owned())
    }

    const PW: &str = "correct horse battery";

    #[test]
    fn the_password_read_is_the_text_typed_for_every_line_ending() {
        for input in [format!("{PW}\n"), format!("{PW}\r\n"), PW.to_owned()] {
            assert_eq!(typed(Scripted::piped(&input)).unwrap(), PW, "{input:?}");
        }
        // Inner and leading spaces are part of the password.
        assert_eq!(
            typed(Scripted::piped(" two  words here \n")).unwrap(),
            " two  words here "
        );
        // A different text gives a different result (the input is really read).
        assert_ne!(
            typed(Scripted::piped("another long password\n")).unwrap(),
            PW
        );
    }

    #[test]
    fn a_terminal_gets_two_prompts_on_stderr_and_returns_the_text_typed() {
        let mut term = Scripted::tty(&format!("{PW}\n{PW}\n"));
        let got = read_password(&mut term, &alice()).unwrap();
        assert_eq!(got.expose_secret(), PW);
        assert_eq!(term.err, b"password: repeat password: ");
        assert_eq!(term.out.len(), 0);
    }

    #[test]
    fn a_terminal_mismatch_is_refused_whichever_entry_differs() {
        let other = "another long password";
        for input in [format!("{PW}\n{other}\n"), format!("{other}\n{PW}\n")] {
            assert!(
                matches!(typed(Scripted::tty(&input)), Err(UserError::Mismatch)),
                "{input:?}"
            );
        }
        // Matching but breaking a rule is the rule's refusal, not a mismatch.
        assert!(matches!(
            typed(Scripted::tty("short\nshort\n")),
            Err(UserError::Password(InvalidPassword::TooShort))
        ));
    }
}
