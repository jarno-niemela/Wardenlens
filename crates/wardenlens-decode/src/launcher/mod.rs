//! `wardenlens decode-child PROGRAM`: the process limits **itself**, then replaces itself with the decoder (ADR 0017 section 2).
//!
//! Every call is a safe function, so no `pre_exec` is needed. The limits, Landlock and seccomp are per thread: the caller runs this before a
//! runtime, a thread, the configuration or a key exists. A step that fails ends the process and the decoder is never started.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod limits;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod sandbox;

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rustix::process::Uid;

use crate::refusal::Refusal;

/// Why the launcher did not start the decoder.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(
    not(all(target_os = "linux", target_arch = "x86_64")),
    expect(
        dead_code,
        reason = "only the x86_64 sandbox builds the other variants"
    )
)]
pub(crate) enum LaunchError {
    #[error("expected one argument, the absolute path of the decoder")]
    Usage,
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    #[error("the sandbox knows only the system calls of x86_64 linux")]
    UnsupportedTarget,
    #[error("the task limit does not bind root; run the service as another user")]
    Root,
    #[error("{0} descriptors above 2 are open and the decoder would inherit them")]
    OpenDescriptors(usize),
    #[error("cannot read {what}: {source}")]
    Proc {
        what: &'static str,
        source: io::Error,
    },
    #[error("/proc shows no task of this user, so the task limit cannot be set")]
    NoTasks,
    #[error("cannot set {what}: {source}")]
    Limit {
        what: &'static str,
        source: io::Error,
    },
    #[error("the decoder {} does not exist", .0.display())]
    ProgramMissing(PathBuf),
    #[error("cannot open the decoder: {0}")]
    ProgramUnreadable(io::Error),
    #[error("landlock abi 6 (linux 6.12) is required: {0}")]
    Landlock(String),
    #[error("cannot install the system call filter: {0}")]
    Seccomp(String),
    #[error("cannot execute the decoder: {0}")]
    Exec(io::Error),
}

impl LaunchError {
    /// How the parent sees it.
    fn refusal(&self) -> Refusal {
        match self {
            Self::ProgramMissing(_) => Refusal::ProgramMissing,
            Self::Usage | Self::ProgramUnreadable(_) | Self::Exec(_) => Refusal::NotExecuted,
            _ => Refusal::SandboxUnavailable,
        }
    }
}

/// Runs the launcher with the arguments after `decode-child`: exactly one, the absolute path of the decoder. Returns only when the decoder was
/// not started, after one line on stderr that names the cause. The exit code and the line's start tell the supervisor which kind it was.
///
/// The process that becomes the decoder does not die with the service: Linux can only tie it to the parent **thread**, and a tokio thread may end while
/// the service goes on. A service that is killed leaves its decoders at the end of their input, where ffmpeg exits. One that was taken over can stay,
/// in its sandbox, until somebody or the end of the container kills it.
///
/// The process must have one thread, and only stdin, stdout and stderr open.
pub fn decode_child(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let mut args = args.into_iter();
    let error = match (args.next().map(PathBuf::from), args.next()) {
        (Some(program), None) if program.is_absolute() => {
            launch(&program, rustix::process::geteuid())
        }
        _ => LaunchError::Usage,
    };
    let refusal = error.refusal();
    // A closed stderr is no reason to change the exit code, which still says what happened.
    let _ = writeln!(io::stderr(), "{}{error}", refusal.marker());
    ExitCode::from(refusal.code())
}

/// The steps in the order of ADR 0017 section 2. Returns the step that failed.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn launch(program: &Path, user: Uid) -> LaunchError {
    use std::os::unix::process::CommandExt as _;

    let limited = limits::refuse_root(user)
        .and_then(|()| limits::no_other_descriptor())
        .and_then(|()| limits::lower_priority())
        .and_then(|()| limits::one_core())
        .and_then(|()| limits::resources())
        .and_then(|()| sandbox::only_file(program))
        .and_then(|()| sandbox::only_calls());
    match limited {
        Err(e) => e,
        Ok(()) => LaunchError::Exec(
            std::process::Command::new(program)
                .args(crate::DECODER_ARGS)
                .env_clear()
                .exec(),
        ),
    }
}

/// The call numbers of the filter are those of `x86_64` linux: any other target has no sandbox, so no decoder.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn launch(_program: &Path, _user: Uid) -> LaunchError {
    LaunchError::UnsupportedTarget
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    /// Refused before anything else: this test process keeps its priority and its limits.
    #[test]
    fn root_is_the_first_thing_that_is_refused() {
        let error = launch(Path::new("/nonexistent/decoder"), Uid::ROOT);
        assert!(matches!(error, LaunchError::Root), "{error}");
    }
}
