//! Why a decoder session ended.

use std::fmt;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;

use wardenlens_core::live::{LiveEndReason, LiveError};

use crate::frame::FRAME_BYTES;
use crate::refusal::Refusal;
use crate::stderr::MAX_STDERR_BYTES;

/// The observed cause, one variant each.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeEnd {
    /// No subscription, so no child was started.
    #[error("no video to decode: {0}")]
    NoSubscription(LiveError),
    /// The subscription ended (`lagged` when the child was too slow), and then the child ended well or was given 5 s to do so.
    #[error("the video ended: {}", .0.as_str())]
    InputEnded(LiveEndReason),
    /// The decoder's file does not exist.
    #[error("the decoder program is missing")]
    ProgramMissing,
    /// A check, a limit or the sandbox of the launcher failed; the decoder was not started.
    #[error("the decoder sandbox is unavailable")]
    SandboxUnavailable,
    /// The launcher could not be started, or a pipe or the wait for the child failed.
    #[error("cannot {step}: {source}")]
    Io {
        /// What was tried.
        step: &'static str,
        /// The cause.
        source: io::Error,
    },
    /// The child ended by itself. Code 0 before the end of the input is a failure too: a damaged stream ends ffmpeg early with it.
    #[error("the decoder exited with code {0}")]
    Exited(i32),
    /// Somebody else killed the child, or it crashed.
    #[error("the decoder was killed by signal {0}")]
    Killed(i32),
    /// The child wrote over 1 MiB to stderr.
    #[error("the decoder wrote over {MAX_STDERR_BYTES} bytes of messages")]
    StderrFlood,
    /// No first frame within 10 s of the start, and no video for the last 2.5 s: the camera went silent, and the decoder is not to blame.
    #[error("the video went silent before the first frame")]
    SilentVideo,
    /// No first frame within 10 s of the start, though video came.
    #[error("the decoder gave no first frame in time")]
    NoFirstFrame,
    /// No frame for 5 s while fragments arrived.
    #[error("the decoder stopped giving frames")]
    Stalled,
    /// The child ended inside a frame.
    #[error("the decoder ended after {got} of the {FRAME_BYTES} bytes of a frame")]
    ShortFrame {
        /// Bytes of the last frame.
        got: usize,
    },
    /// The child gave frames for media time that no fragment has reached.
    #[error("the decoder gave more frames than the video has")]
    AheadOfInput,
    /// The child gave a frame in over 1024 pieces: each one costs the service CPU time.
    #[error("the decoder gave a frame in too many pieces")]
    TinyWrites,
    /// The child closed its output and kept running.
    #[error("the decoder closed its output but did not exit")]
    OutputClosed,
}

impl DecodeEnd {
    /// The cause when the child ended by itself, after `partial` bytes of an unfinished frame.
    pub(crate) fn from_status(status: ExitStatus, stderr: &[u8], partial: usize) -> Self {
        let Some(code) = status.code() else {
            // A process without an exit code was ended by a signal; 0 is no signal.
            return Self::Killed(status.signal().unwrap_or(0));
        };
        match Refusal::from_exit(code, stderr) {
            Some(Refusal::SandboxUnavailable) => Self::SandboxUnavailable,
            Some(Refusal::ProgramMissing) => Self::ProgramMissing,
            // The message on stderr says why.
            Some(Refusal::NotExecuted) | None if partial == 0 => Self::Exited(code),
            _ => Self::ShortFrame { got: partial },
        }
    }
}

/// The end of one session. Its `Display` is the one log line: the cause, then what the child wrote to stderr, escaped.
#[derive(Debug)]
#[non_exhaustive]
pub struct Ended {
    /// The cause.
    pub cause: DecodeEnd,
    /// The first 4 KiB of the child's stderr. Every character but printable ASCII is escaped, so it is one safe line.
    pub stderr: String,
}

impl fmt::Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.cause)?;
        if !self.stderr.is_empty() {
            write!(f, "; it wrote: {}", self.stderr)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cause(raw: i32, stderr: &str, partial: usize) -> String {
        format!(
            "{:?}",
            DecodeEnd::from_status(ExitStatus::from_raw(raw), stderr.as_bytes(), partial)
        )
    }

    #[test]
    fn each_way_to_end_has_its_own_cause() {
        let exit = |code: i32| code << 8;
        assert_eq!(cause(exit(0), "", 0), "Exited(0)");
        assert_eq!(cause(exit(183), "bad", 0), "Exited(183)");
        assert_eq!(cause(exit(0), "", 7), "ShortFrame { got: 7 }");
        assert_eq!(cause(9, "", 0), "Killed(9)");
        assert_eq!(cause(11, "", 7), "Killed(11)");
        let refused = |r: Refusal| cause(exit(i32::from(r.code())), r.marker(), 0);
        assert_eq!(refused(Refusal::SandboxUnavailable), "SandboxUnavailable");
        assert_eq!(refused(Refusal::ProgramMissing), "ProgramMissing");
        assert_eq!(refused(Refusal::NotExecuted), "Exited(122)");
        assert_eq!(cause(exit(120), "an ffmpeg message", 0), "Exited(120)");
    }

    #[test]
    fn the_log_line_has_the_cause_and_the_messages() {
        let ended = |stderr: &str| Ended {
            cause: DecodeEnd::Exited(1),
            stderr: stderr.to_owned(),
        };
        assert_eq!(ended("").to_string(), "the decoder exited with code 1");
        assert_eq!(
            ended("bad").to_string(),
            "the decoder exited with code 1; it wrote: bad"
        );
    }
}
