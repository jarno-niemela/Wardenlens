// ADR 0017 section 2 as a prototype: limit THIS process with safe calls only, then exec the program given as arguments.
// Build in a scratch crate (nothing here is a dependency of the workspace):
//   [dependencies] landlock = "=0.4.8", seccompiler = "=0.5.0", rustix = { version = "=1.1.6", features = ["process", "thread"] }
// Run: sandbox PROGRAM [ARG...]    PROGRAM must be a static executable: no file at all can be opened afterwards.
#![forbid(unsafe_code)]
#[cfg(not(target_arch = "x86_64"))]
compile_error!("the call numbers below are x86_64; the product reports sandbox_unavailable on any other target");
use std::os::unix::process::CommandExt;

use landlock::{ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, Scope};
use rustix::process::{Resource, Rlimit, geteuid, nice, setrlimit};
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
use seccompiler::{BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule, TargetArch};

type Error = Box<dyn std::error::Error>;

/// The calls of the pinned static ffmpeg (strace -f, five synthetic streams and one damaged one), except `openat`, `readlinkat` and
/// `ioctl`, whose refusal it takes without harm. The last line: calls it may need that no trace showed.
const PASS: &[i64] = &[
    0, 1, 3, 9, 10, 11, 12, 13, 14, 28, 32, // read write close mmap mprotect munmap brk rt_sigaction rt_sigprocmask madvise dup
    59, 60, 98, 158, 202, 204, 218, // execve exit getrusage arch_prctl futex sched_getaffinity set_tid_address
    231, 273, 318, 334, // exit_group set_robust_list getrandom rseq
    15, 25, 219, 228, // rt_sigreturn mremap restart_syscall clock_gettime
];
const CLONE: i64 = 56;
const FCNTL: i64 = 72;
const PRCTL: i64 = 157;
const PRLIMIT64: i64 = 302;
const CLONE3: i64 = 435;
const CLONE_THREAD: u64 = 0x1_0000;

fn main() -> Result<(), Error> {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().ok_or("usage: sandbox PROGRAM [ARG...]")?;
    // The product does this before a runtime, a thread, the configuration or a key exists: the limits, Landlock and seccomp are per thread.
    no_other_descriptor()?;
    one_core()?;
    if nice(15)? < 15 { return Err("nice 15 was refused".into()) }
    let tasks = tasks_of_this_user()? + 64; // checked only when THIS process starts a thread; the service has no such limit
    for (what, n) in [(Resource::As, 512 << 20), (Resource::Core, 0), (Resource::Fsize, 0), (Resource::Nofile, 16), (Resource::Nproc, tasks)] {
        setrlimit(what, Rlimit { current: Some(n), maximum: Some(n) })?;
    }
    // Landlock also sets no_new_privs. HardRequirement: an older kernel is an error, never a weaker sandbox.
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V6))?
        .handle_access(AccessNet::from_all(ABI::V6))?
        .scope(Scope::from_all(ABI::V6))?
        .create()?
        .add_rule(PathBeneath::new(PathFd::new(&program)?, AccessFs::Execute | AccessFs::ReadFile))?
        .restrict_self()?;
    // Two filters, because one has one answer for everything it refuses. clone3 hides its flags in memory, so it must look absent
    // (ENOSYS): the C library then uses clone. The kernel takes the stricter answer of the two.
    apply(vec![(CLONE3, vec![])], SeccompAction::Allow, SeccompAction::Errno(38))?;
    let only = |arg, op, value| -> Result<Vec<SeccompRule>, Error> {
        Ok(vec![SeccompRule::new(vec![SeccompCondition::new(arg, SeccompCmpArgLen::Dword, op, value)?])?])
    };
    let mut pass: Vec<(i64, Vec<SeccompRule>)> = PASS.iter().map(|&n| (n, vec![])).collect();
    pass.push((CLONE3, vec![]));
    pass.push((CLONE, only(0, SeccompCmpOp::MaskedEq(CLONE_THREAD), CLONE_THREAD)?)); // threads, no processes
    let mut fcntl = only(1, SeccompCmpOp::Eq, 1)?; // F_GETFD
    fcntl.extend(only(1, SeccompCmpOp::Eq, 2)?); // F_SETFD
    pass.push((FCNTL, fcntl));
    pass.push((PRCTL, only(0, SeccompCmpOp::Eq, 15)?)); // PR_SET_NAME
    pass.push((PRLIMIT64, only(0, SeccompCmpOp::Eq, 0)?)); // its own limits
    apply(pass, SeccompAction::Errno(1), SeccompAction::Allow)?; // EPERM, not a kill, so the cause is visible
    Err(std::process::Command::new(program).args(args).env_clear().exec().into())
}

fn apply(rules: Vec<(i64, Vec<SeccompRule>)>, other: SeccompAction, matching: SeccompAction) -> Result<(), Error> {
    let program: BpfProgram = SeccompFilter::new(rules.into_iter().collect(), other, matching, TargetArch::x86_64)?.try_into()?;
    Ok(seccompiler::apply_filter(&program)?)
}

/// Landlock does not cover what is already open. The descriptor that lists the directory is gone when the names are looked at.
fn no_other_descriptor() -> Result<(), Error> {
    let names: Vec<_> = std::fs::read_dir("/proc/self/fd")?.map(|e| e.map(|e| e.path())).collect::<Result<_, _>>()?;
    let open = names.iter().filter(|p| p.symlink_metadata().is_ok());
    let above = open.filter(|p| p.file_name().and_then(|n| n.to_str()?.parse::<u32>().ok()).is_none_or(|n| n > 2)).count();
    if above > 0 { Err(format!("{above} descriptors above 2 are open").into()) } else { Ok(()) }
}

/// One core for all decoders, the last one allowed: a decoder that spins costs the service this core at most.
fn one_core() -> Result<(), Error> {
    let all = sched_getaffinity(None)?;
    let last = (0..CpuSet::MAX_CPU).rev().find(|&n| all.is_set(n)).ok_or("no core")?;
    let mut one = CpuSet::new();
    one.set(last);
    Ok(sched_setaffinity(None, &one)?)
}

/// Threads of all processes of this uid that /proc shows. RLIMIT_NPROC counts the same. It does not bind root, so root is refused.
fn tasks_of_this_user() -> Result<u64, Error> {
    let uid = geteuid();
    if uid.is_root() { return Err("the task limit does not bind root".into()) }
    let mut sum = 0;
    for entry in std::fs::read_dir("/proc")? {
        // A process that ends while it is read is no error; an unreadable /proc gives 0 and is.
        let Ok(text) = std::fs::read_to_string(entry?.path().join("status")) else { continue };
        let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.split_whitespace().next()?.parse::<u64>().ok());
        if field("Uid:") == Some(uid.as_raw().into()) { sum += field("Threads:").unwrap_or(0) }
    }
    if sum == 0 { Err("cannot count the tasks of this user".into()) } else { Ok(sum) }
}
