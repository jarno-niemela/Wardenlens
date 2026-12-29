//! Steps 4 and 5 of the launcher: Landlock and the system call pass-list. The numbers are `x86_64`.

use std::io;
use std::path::Path;

use landlock::{
    ABI, Access as _, AccessFs, AccessNet, CompatLevel, Compatible as _, PathBeneath, PathFd,
    PathFdError, Ruleset, RulesetAttr as _, RulesetCreatedAttr as _, RulesetError, Scope,
};
use seccompiler::{
    BackendError, BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition,
    SeccompFilter, SeccompRule, TargetArch,
};

use super::LaunchError;

/// The calls the pinned ffmpeg makes (`strace -f`; ADR 0017 section 2), then those it may need though no trace showed them. Traced again on
/// every ffmpeg update. `openat`, `readlinkat` and `ioctl` are refused on purpose: it takes that without harm.
const PASS: [i64; 26] = [
    0,   // read
    1,   // write
    3,   // close
    9,   // mmap
    10,  // mprotect
    11,  // munmap
    12,  // brk
    13,  // rt_sigaction
    14,  // rt_sigprocmask
    28,  // madvise
    32,  // dup
    59,  // execve: Landlock leaves one file to execute
    60,  // exit
    98,  // getrusage
    158, // arch_prctl
    202, // futex
    204, // sched_getaffinity
    218, // set_tid_address
    231, // exit_group
    273, // set_robust_list
    318, // getrandom
    334, // rseq
    15,  // rt_sigreturn, not traced
    25,  // mremap, not traced
    219, // restart_syscall, not traced
    228, // clock_gettime, not traced
];
const CLONE: i64 = 56;
const FCNTL: i64 = 72;
const PRCTL: i64 = 157;
const PRLIMIT64: i64 = 302;
const CLONE3: i64 = 435;

const CLONE_THREAD: u64 = 0x1_0000;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const PR_SET_NAME: u64 = 15;
const EPERM: u32 = 1;
const ENOSYS: u32 = 38;

/// Leaves `program` as the only file of the file system, no TCP and no signal to a process outside. Also sets `no_new_privs`.
///
/// A hard requirement: an older kernel is an error, never a weaker sandbox.
pub(super) fn only_file(program: &Path) -> Result<(), LaunchError> {
    let failed = |e: RulesetError| LaunchError::Landlock(e.to_string());
    let ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V6))
        .and_then(|r| r.handle_access(AccessNet::from_all(ABI::V6)))
        .and_then(|r| r.scope(Scope::from_all(ABI::V6)))
        .and_then(Ruleset::create)
        .map_err(failed)?;
    let file = PathFd::new(program).map_err(|e| match e {
        PathFdError::OpenCall { source, .. } => match source.kind() {
            // A file where the path has a directory: the decoder is missing too.
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
                LaunchError::ProgramMissing(program.to_path_buf())
            }
            _ => LaunchError::ProgramUnreadable(source),
        },
        other => LaunchError::ProgramUnreadable(io::Error::other(other)),
    })?;
    ruleset
        .add_rule(PathBeneath::new(
            file,
            AccessFs::Execute | AccessFs::ReadFile,
        ))
        .and_then(landlock::RulesetCreated::restrict_self)
        .map_err(failed)?;
    Ok(())
}

/// Leaves the calls of the pass-list; everything else is `EPERM`, not a kill, so the cause of a failure is visible.
///
/// Two filters, because one has one answer for all it refuses. `clone3` hides its flags in memory, where a filter cannot look, so it must seem
/// absent (`ENOSYS`): the C library then uses `clone`. The kernel takes the stricter answer of the two filters.
pub(super) fn only_calls() -> Result<(), LaunchError> {
    install(
        vec![(CLONE3, vec![])],
        SeccompAction::Allow,
        SeccompAction::Errno(ENOSYS),
    )?;
    let rules = pass_list().map_err(|e| LaunchError::Seccomp(e.to_string()))?;
    install(rules, SeccompAction::Errno(EPERM), SeccompAction::Allow)
}

type Rules = Vec<(i64, Vec<SeccompRule>)>;

fn pass_list() -> Result<Rules, BackendError> {
    // The 32 low bits: all that the kernel reads of these arguments.
    let only = |argument, operator, value| {
        let condition = SeccompCondition::new(argument, SeccompCmpArgLen::Dword, operator, value)?;
        SeccompRule::new(vec![condition])
    };
    let mut rules: Rules = PASS.iter().map(|&call| (call, vec![])).collect();
    rules.extend([
        // The first filter answers it.
        (CLONE3, vec![]),
        // Threads, no processes.
        (
            CLONE,
            vec![only(0, SeccompCmpOp::MaskedEq(CLONE_THREAD), CLONE_THREAD)?],
        ),
        // Never F_SETOWN, F_SETSIG or O_ASYNC: with those a pipe can send a signal to the service.
        (
            FCNTL,
            vec![
                only(1, SeccompCmpOp::Eq, F_GETFD)?,
                only(1, SeccompCmpOp::Eq, F_SETFD)?,
            ],
        ),
        (PRCTL, vec![only(0, SeccompCmpOp::Eq, PR_SET_NAME)?]),
        // Its own limits (pid 0), not those of the service.
        (PRLIMIT64, vec![only(0, SeccompCmpOp::Eq, 0)?]),
    ]);
    Ok(rules)
}

fn install(
    rules: Rules,
    otherwise: SeccompAction,
    matching: SeccompAction,
) -> Result<(), LaunchError> {
    let filter = SeccompFilter::new(
        rules.into_iter().collect(),
        otherwise,
        matching,
        TargetArch::x86_64,
    )
    .and_then(BpfProgram::try_from)
    .map_err(|e| LaunchError::Seccomp(e.to_string()))?;
    seccompiler::apply_filter(&filter).map_err(|e| LaunchError::Seccomp(e.to_string()))
}
