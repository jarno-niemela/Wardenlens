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
}
