//! `wardenlens user add|list|passwd|disable|delete|role` (#294, ADR 0009 section 2.6): the web UI
//! users in the index at `database.path`. User management exists only here, on the host.
//!
//! * Passwords never come from argv (there is no such argument). On a terminal the password is
//!   asked for twice without echo and the two must match; otherwise it is one line of stdin, of
//!   which exactly one trailing `\n` or `\r\n` is removed. The rules of ADR 0009 section 2.3
//!   (`wardenlens_core::user::check_password`) are checked before anything is hashed. The bytes
//!   are held in a zeroising buffer and leave it only as a [`SecretString`]; nothing here formats
//!   a password into an output or an error (SEC-5, SEC-6).
//! * The hash is `wardenlens_api::hash_new_password`: the codec and the current cost a login
//!   verifies at, so a user made here can log in and is not rehashed.
//! * `passwd`, `disable` and `delete` delete the user's sessions in the same transaction (the
//!   index does it). `passwd` clears nothing else; a running service sees the change within its
//!   cache refresh (ADR 0009 section 7).
//! * `list` prints name, role, disabled and created time, never a hash.
//!
//! Exit codes: 0 success; 1 an unknown user or an invalid config; 2 anything else (the index, the
//! input or the clock could not be used, the user limit); 3 the user already exists; 4 an invalid
//! user name or password, including a prompt that was not repeated identically.

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use secrecy::SecretString;
use wardenlens_api::{PasswordError, hash_new_password};
use wardenlens_core::auth_store::{ChangeOutcome, NewUser};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{
    InvalidPassword, InvalidUsername, MAX_PASSWORD_LEN, Role, UserRecord, Username, check_password,
};
use wardenlens_index::{Index, IndexError};
use zeroize::Zeroizing;

use super::{Context, report_error};
use crate::args::UserCommand;
use crate::config_file::{ConfigFileError, load, resolve_path};
use crate::terminal::{StdTerminal, Terminal};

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

/// What the arguments and, for `add` and `passwd`, the password input asked for; made before any
/// file is opened, so a bad argument or password changes nothing.
enum Parsed {
    Add(Username, Role, SecretString),
    List,
    Passwd(Username, SecretString),
    Disable(Username),
    Delete(Username),
    SetRole(Username, Role),
}

fn name(s: &str) -> Result<Username, UserError> {
    Username::parse(s).map_err(UserError::Name)
}

fn run(cmd: &UserCommand, ctx: &Context<'_>, term: &mut impl Terminal) -> Result<(), UserError> {
    let parsed = match cmd {
        UserCommand::Add { name: n, role } => {
            let n = name(n)?;
            let pw = read_password(term, &n)?;
            Parsed::Add(n, Role::from(*role), pw)
        }
        UserCommand::List => Parsed::List,
        UserCommand::Passwd { name: n } => {
            let n = name(n)?;
            let pw = read_password(term, &n)?;
            Parsed::Passwd(n, pw)
        }
        UserCommand::Disable { name: n } => Parsed::Disable(name(n)?),
        UserCommand::Delete { name: n } => Parsed::Delete(name(n)?),
        UserCommand::Role { name: n, role } => Parsed::SetRole(name(n)?, Role::from(*role)),
    };
    let config = load(&resolve_path(ctx.config_flag, ctx.env)?)?;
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
                now,
            };
            match index.add_user(&new) {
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
            let hash = hash_new_password(&pw).map_err(UserError::Hash)?;
            let out = index
                .set_user_password(&n, &hash, now)
                .map_err(UserError::Index)?;
            changed(out, &n)?;
            notice(
                term,
                &format!("changed the password of {n} and ended its sessions"),
            );
        }
        Parsed::Disable(n) => {
            changed(index.disable_user(&n).map_err(UserError::Index)?, &n)?;
            notice(term, &format!("disabled {n} and ended its sessions"));
        }
        Parsed::Delete(n) => {
            changed(index.delete_user(&n).map_err(UserError::Index)?, &n)?;
            notice(term, &format!("deleted {n}"));
        }
        Parsed::SetRole(n, role) => {
            changed(index.set_user_role(&n, role).map_err(UserError::Index)?, &n)?;
            notice(term, &format!("{n} is now {role}"));
        }
    }
    Ok(())
}

fn changed(outcome: ChangeOutcome, n: &Username) -> Result<(), UserError> {
    match outcome {
        ChangeOutcome::Changed => Ok(()),
        ChangeOutcome::NotFound => Err(UserError::NotFound {
            name: n.as_str().to_owned(),
        }),
    }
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

/// Removes exactly one line ending (`\n` or `\r\n`).
fn strip_line_end(bytes: &[u8]) -> &[u8] {
    match bytes.strip_suffix(b"\n") {
        Some(b) => b.strip_suffix(b"\r").unwrap_or(b),
        None => bytes,
    }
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
