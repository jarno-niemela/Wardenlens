//! How the launcher tells the supervisor that the decoder was not started: an exit code and the start of one line on stderr. Both must agree,
//! because ffmpeg may end with any exit code.

/// Why the launcher ended without a decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// A check, a limit or the sandbox failed.
    SandboxUnavailable,
    /// The decoder's file does not exist.
    ProgramMissing,
    /// The launcher was called wrongly, or the kernel refused to execute the file.
    NotExecuted,
}

impl Refusal {
    const ALL: [Self; 3] = [
        Self::SandboxUnavailable,
        Self::ProgramMissing,
        Self::NotExecuted,
    ];

    pub(crate) const fn code(self) -> u8 {
        match self {
            Self::SandboxUnavailable => 120,
            Self::ProgramMissing => 121,
            Self::NotExecuted => 122,
        }
    }

    pub(crate) const fn marker(self) -> &'static str {
        match self {
            Self::SandboxUnavailable => "decode-child: sandbox unavailable: ",
            Self::ProgramMissing => "decode-child: program missing: ",
            Self::NotExecuted => "decode-child: not executed: ",
        }
    }

    /// The refusal that an exit code and the first bytes of stderr state together.
    pub(crate) fn from_exit(code: i32, stderr: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|r| i32::from(r.code()) == code && stderr.starts_with(r.marker().as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_needs_its_own_code_and_its_own_line() {
        for r in Refusal::ALL {
            let line = format!("{}because", r.marker());
            assert_eq!(
                Refusal::from_exit(i32::from(r.code()), line.as_bytes()),
                Some(r)
            );
            assert_eq!(Refusal::from_exit(1, line.as_bytes()), None);
            assert_eq!(Refusal::from_exit(i32::from(r.code()), b"other"), None);
            for other in Refusal::ALL.into_iter().filter(|o| *o != r) {
                let code = i32::from(other.code());
                assert_eq!(Refusal::from_exit(code, line.as_bytes()), None);
            }
        }
    }
}
