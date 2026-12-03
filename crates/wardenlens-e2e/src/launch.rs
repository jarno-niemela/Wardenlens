//! Starting Chrome (ADR 0011 section 2, "Launch and the safety rule"): the constant shell script, the
//! environment allow-list builder and the kill handle.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;

use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal};

use crate::args::chrome_args;
use crate::discover::SHELL;
use crate::error::Error;
use crate::layout::BrowserDir;

/// The constant script (SEC-5): the Chrome path is `$0`, its arguments `$@`, never spliced in. The shell
/// turns the child's stdin pipe into fd 3 (Chrome reads commands there) and its stdout pipe into fd 4
/// (Chrome writes there), then points fds 0 and 1 at `/dev/null`. This replaces `pre_exec`, which is
/// `unsafe`.
pub(crate) const SCRIPT: &str = r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#;

/// The only environment variables Chrome gets.
#[cfg(test)]
pub(crate) const ENV_KEYS: [&str; 5] = ["PATH", "HOME", "TMPDIR", "FONTCONFIG_FILE", "TZ"];

/// The allow-list environment of the Chrome process: `PATH` copied from `parent_env`, `HOME` the profile
/// directory, `TMPDIR` `<dir>/tmp`, `FONTCONFIG_FILE` `<dir>/fonts.conf` and `TZ=UTC`. Nothing else, so no
/// `LANG`, `LC_*`, proxy variable, `DISPLAY` or `XDG_*`. The process environment is never read here and
/// never modified (`set_var` is `unsafe`).
pub(crate) fn chrome_env(
    parent_env: &BTreeMap<String, String>,
    dir: &BrowserDir,
) -> BTreeMap<String, String> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut env = BTreeMap::new();
    if let Some(p) = parent_env.get("PATH") {
        env.insert("PATH".to_owned(), p.clone());
    }
    env.insert("HOME".to_owned(), path(&dir.profile));
    env.insert("TMPDIR".to_owned(), path(&dir.tmp));
    env.insert("FONTCONFIG_FILE".to_owned(), path(&dir.fonts_conf));
    env.insert("TZ".to_owned(), "UTC".to_owned());
    env
}

/// The command that starts Chrome: `<shell> -c <SCRIPT> <chrome> <args...>` with a cleared environment
/// and piped stdin, stdout and stderr. The shell is `/bin/sh` ([`SHELL`]); it is a parameter only so a
/// test can make the start itself fail.
///
/// # Errors
///
/// [`Error::NonUtf8Path`] when the profile path cannot be an argument.
pub(crate) fn chrome_command(
    shell: &Path,
    chrome: &Path,
    dir: &BrowserDir,
    parent_env: &BTreeMap<String, String>,
) -> Result<Command, Error> {
    let mut cmd = Command::new(shell);
    cmd.arg("-c")
        .arg(SCRIPT)
        .arg(chrome)
        .args(chrome_args(&dir.profile)?)
        .env_clear()
        .envs(chrome_env(parent_env, dir))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Chrome and everything it starts (its zygote, renderers, NetworkService) are in a process group
        // of their own, whose id is the pid of the shell that becomes Chrome: the kill takes them all.
        .process_group(0);
    Ok(cmd)
}

/// Kills Chrome: **the whole process group** (the child was spawned with `process_group(0)`, so the group
/// id is the child's pid) and the child itself by a pidfd.
///
/// Why a recycled pgid cannot be signalled: the group is signalled **only while the child has not been
/// reaped**. A pid that names a process (a zombie included) cannot be handed out again, and while the
/// child's pid is in use no other process can become a group with that id. This is checked, not assumed:
/// the pidfd is asked (`waitid` with `WNOWAIT`) whether the child still exists, and only then is the group signalled. The
/// check and the signal are two calls, and the waiter thread may reap the child between them; the group id
/// could then be reused only after the kernel's pid counter wraps (`pid_max`, millions of forks) within
/// those microseconds, which is the residual stated. A child that is already gone is success, and its
/// group is not signalled (it may be a reused id).
#[derive(Debug)]
pub(crate) struct Killer {
    pidfd: OwnedFd,
    pgid: Pid,
}

impl Killer {
    fn for_child(child: &Child) -> io::Result<Self> {
        let pid = Pid::from_child(child);
        let pidfd = rustix::process::pidfd_open(pid, PidfdFlags::empty())?;
        Ok(Self { pidfd, pgid: pid })
    }

    /// Sends SIGKILL to the group and to the child. A process that is already gone is success.
    pub(crate) fn kill(&self) -> io::Result<()> {
        // Is the child still there (running, or exited and not yet reaped)? Asked of the pidfd with
        // `waitid(P_PIDFD, WNOHANG | WNOWAIT)`: `ECHILD` means it was reaped; anything else means its pid
        // is still held, and `WNOWAIT` leaves a zombie for the waiter thread to reap.
        let child_exists = match rustix::process::waitid(
            rustix::process::WaitId::PidFd(self.pidfd.as_fd()),
            rustix::process::WaitIdOptions::EXITED
                | rustix::process::WaitIdOptions::NOHANG
                | rustix::process::WaitIdOptions::NOWAIT,
        ) {
            Ok(_) => true,
            Err(Errno::CHILD) => false,
            Err(e) => return Err(e.into()),
        };
        let group = if child_exists {
            match rustix::process::kill_process_group(self.pgid, Signal::KILL) {
                Ok(()) | Err(Errno::SRCH) => Ok(()),
                Err(e) => Err(io::Error::from(e)),
            }
        } else {
            Ok(())
        };
        let child = match rustix::process::pidfd_send_signal(&self.pidfd, Signal::KILL) {
            Ok(()) | Err(Errno::SRCH) => Ok(()),
            Err(e) => Err(io::Error::from(e)),
        };
        group.and(child)
    }
}

/// A started Chrome with its pipe ends.
#[derive(Debug)]
pub(crate) struct Spawned {
    pub(crate) child: Child,
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: ChildStdout,
    pub(crate) stderr: ChildStderr,
    pub(crate) killer: Arc<Killer>,
}

/// Starts Chrome.
///
/// # Errors
///
/// [`Error::Spawn`] with the OS error.
pub(crate) fn spawn_chrome(
    chrome: &Path,
    dir: &BrowserDir,
    parent_env: &BTreeMap<String, String>,
) -> Result<Spawned, Error> {
    spawn_with_shell(Path::new(SHELL), chrome, dir, parent_env)
}

fn spawn_with_shell(
    shell: &Path,
    chrome: &Path,
    dir: &BrowserDir,
    parent_env: &BTreeMap<String, String>,
) -> Result<Spawned, Error> {
    let spawn_err = |source| Error::Spawn {
        path: chrome.to_path_buf(),
        source,
    };
    let mut child = chrome_command(shell, chrome, dir, parent_env)?
        .spawn()
        .map_err(spawn_err)?;
    let killer = match Killer::for_child(&child) {
        Ok(k) => Arc::new(k),
        Err(e) => {
            // Without a handle the child cannot be controlled: do not leave it running.
            let _kill = child.kill();
            let _reap = child.wait();
            return Err(spawn_err(e));
        }
    };
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _kill = child.kill();
        let _reap = child.wait();
        return Err(spawn_err(io::Error::other("a pipe was not created")));
    };
    Ok(Spawned {
        child,
        stdin,
        stdout,
        stderr,
        killer,
    })
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
