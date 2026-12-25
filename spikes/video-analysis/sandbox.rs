// ADR 0017 section 2 as a prototype: limit THIS process with safe calls only, then exec the program given as arguments.
// Build in a scratch crate (nothing here is a dependency of the workspace):
//   [dependencies] landlock = "=0.4.8", seccompiler = "=0.5.0", rustix = { version = "=1.1.6", features = ["process"] }
// Run: sandbox PROGRAM [ARG...]    PROGRAM must be a static executable: nothing else on disk can be opened afterwards.
#![forbid(unsafe_code)]
use std::os::unix::process::CommandExt;

use landlock::{ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr, Scope};
use rustix::process::{Resource, Rlimit, setrlimit};
use seccompiler::{SeccompAction, SeccompFilter, SeccompRule, TargetArch};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().ok_or("usage: sandbox PROGRAM [ARG...]")?;
    for (what, n) in [(Resource::As, 512 << 20), (Resource::Core, 0), (Resource::Fsize, 0), (Resource::Nofile, 16)] {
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
    // Landlock covers TCP only: refuse every socket, and tracing. EPERM, not a kill, so the cause is visible.
    let refused = [libc_nr::SOCKET, libc_nr::SOCKETPAIR, libc_nr::PTRACE, libc_nr::IO_URING_SETUP];
    let rules = refused.into_iter().map(|n| (n, Vec::<SeccompRule>::new())).collect();
    let filter = SeccompFilter::new(rules, SeccompAction::Allow, SeccompAction::Errno(1), TargetArch::x86_64)?;
    let program_filter: seccompiler::BpfProgram = filter.try_into()?;
    seccompiler::apply_filter(&program_filter)?;
    Err(std::process::Command::new(program).args(args).env_clear().exec().into())
}

mod libc_nr {
    // x86_64 system call numbers.
    pub const SOCKET: i64 = 41;
    pub const SOCKETPAIR: i64 = 53;
    pub const PTRACE: i64 = 101;
    pub const IO_URING_SETUP: i64 = 425;
}
