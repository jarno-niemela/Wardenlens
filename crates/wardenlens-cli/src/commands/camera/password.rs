//! Reading the camera password: a no-echo prompt on a terminal, else one line of stdin. Never
//! argv (it would show in `/proc/<pid>/cmdline`, ADR 0002 risk 11).
//!
//! The bytes live in a [`Zeroizing`] buffer and leave it only as a [`SecretString`], which is
//! zeroised on drop and prints nothing. Nothing here is formatted into an error.

use secrecy::SecretString;
use wardenlens_core::camera::MAX_CREDENTIAL_PART_LEN;
use zeroize::Zeroizing;

use crate::terminal::{Terminal, strip_line_end};

/// Room for the password and a line ending or two.
const PIPED_LIMIT: usize = MAX_CREDENTIAL_PART_LEN + 4;

/// Why the password could not be read. Fixed texts only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PasswordError {
    /// Nothing could be read, or it was too long.
    #[error("the password could not be read from stdin or the prompt")]
    Read,
    /// The input is not UTF-8.
    #[error("the password is not valid UTF-8")]
    NotUtf8,
    /// The input has more than one line.
    #[error("the password must be one line; a second line was refused")]
    MoreThanOneLine,
    /// The password is empty.
    #[error("an empty password is refused")]
    Empty,
}

/// Reads the password: the prompt `label` on a terminal, else the whole of stdin, which must be
/// one line.
///
/// # Errors
/// [`PasswordError`].
pub(crate) fn read(term: &mut impl Terminal, label: &str) -> Result<SecretString, PasswordError> {
    let raw: Zeroizing<Vec<u8>> = if term.stdin_is_tty() {
        term.prompt_secret(label).map_err(|_| PasswordError::Read)?
    } else {
        term.read_piped(PIPED_LIMIT)
            .map_err(|_| PasswordError::Read)?
    };
    let line = strip_line_end(&raw);
    if line.contains(&b'\n') {
        return Err(PasswordError::MoreThanOneLine);
    }
    if line.is_empty() {
        return Err(PasswordError::Empty);
    }
    let text = std::str::from_utf8(line).map_err(|_| PasswordError::NotUtf8)?;
    Ok(SecretString::from(text.to_owned()))
}

#[cfg(test)]
pub(super) mod tests {
    use secrecy::ExposeSecret;

    use super::*;

    use crate::terminal::testing::Scripted;

    fn read_piped(input: &str) -> Result<String, PasswordError> {
        read(&mut Scripted::piped(input), "password").map(|s| s.expose_secret().to_owned())
    }

    #[test]
    fn one_line_of_stdin_is_the_password() {
        assert_eq!(read_piped("pw\n").unwrap(), "pw");
        assert_eq!(read_piped("pw\r\n").unwrap(), "pw");
        assert_eq!(read_piped("pw").unwrap(), "pw");
        // Inner spaces and a lone carriage return at the end are part of the password.
        assert_eq!(read_piped(" a b \n").unwrap(), " a b ");
        assert_eq!(read_piped("pw\r").unwrap(), "pw\r");
    }

    #[test]
    fn the_refusals() {
        assert_eq!(read_piped(""), Err(PasswordError::Empty));
        assert_eq!(read_piped("\n"), Err(PasswordError::Empty));
        assert_eq!(read_piped("a\nb\n"), Err(PasswordError::MoreThanOneLine));
        assert_eq!(read_piped("a\n\n"), Err(PasswordError::MoreThanOneLine));
        let too_long = "x".repeat(PIPED_LIMIT + 1);
        assert_eq!(read_piped(&too_long), Err(PasswordError::Read));
        let mut bad = Scripted::piped("");
        bad.input = vec![0xff, 0xfe];
        assert_eq!(
            read(&mut bad, "password").unwrap_err(),
            PasswordError::NotUtf8
        );
    }

    #[test]
    fn a_terminal_gets_a_prompt_on_stderr_and_nothing_on_stdout() {
        let mut term = Scripted::piped("pw\n");
        term.tty = true;
        let secret = read(&mut term, "password").unwrap();
        assert_eq!(secret.expose_secret(), "pw");
        assert_eq!(term.err, b"password: ");
        assert_eq!(term.out.len(), 0);
    }

    #[test]
    fn debug_of_the_secret_shows_nothing() {
        let secret = read(&mut Scripted::piped("sentinel-pw\n"), "password").unwrap();
        assert!(!format!("{secret:?}").contains("sentinel-pw"));
    }
}
