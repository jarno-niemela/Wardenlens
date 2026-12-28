//! Steps 1 to 3 of the launcher: refusals, priority, core and resource limits.

use std::fs;
use std::io;
use std::path::Path;

use rustix::process::{Resource, Rlimit, Uid, geteuid, nice, setrlimit};
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};

use super::LaunchError;

/// The lowest priority of a decoder.
const NICE: i32 = 15;
/// Address space of the decoder.
const MEMORY_BYTES: u64 = 512 * 1024 * 1024;
/// Open files of the decoder: it opens none itself; the three pipes and room for the C library.
const OPEN_FILES: u64 = 16;
/// Tasks that may be added to those of this uid. The kernel counts per user, so decoders that start together, and the service, share this number: each
/// launcher counted before the others had their threads. ffmpeg needs about 10, so some 25 decoders can start at once; those that find no room fail,
/// and their next start counts the others.
const EXTRA_TASKS: u64 = 256;

/// `RLIMIT_NPROC` does not bind root.
pub(super) fn refuse_root(user: Uid) -> Result<(), LaunchError> {
    if user.is_root() {
        return Err(LaunchError::Root);
    }
    Ok(())
}

/// Landlock does not cover what is already open.
pub(super) fn no_other_descriptor() -> Result<(), LaunchError> {
    let failed = |source| LaunchError::Proc {
        what: "/proc/self/fd",
        source,
    };
    let paths = fs::read_dir("/proc/self/fd")
        .and_then(|dir| {
            dir.map(|entry| entry.map(|e| e.path()))
                .collect::<io::Result<Vec<_>>>()
        })
        .map_err(failed)?;
    let mut above = 0_usize;
    for path in paths {
        // A name that is not a number is counted: only 0, 1 and 2 are known to be right.
        let number = path
            .file_name()
            .and_then(|n| n.to_str()?.parse::<u32>().ok());
        if number.is_some_and(|n| n <= 2) {
            continue;
        }
        match path.symlink_metadata() {
            Ok(_) => above = above.saturating_add(1),
            // The descriptor that listed the directory is closed by now.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(failed(e)),
        }
    }
    if above > 0 {
        return Err(LaunchError::OpenDescriptors(above));
    }
    Ok(())
}

/// The service comes first when a core is short.
pub(super) fn lower_priority() -> Result<(), LaunchError> {
    let failed = |source| LaunchError::Limit {
        what: "nice 15",
        source,
    };
    let now = nice(NICE).map_err(|e| failed(e.into()))?;
    if now < NICE {
        return Err(failed(io::Error::other(format!("the kernel gave {now}"))));
    }
    Ok(())
}

/// One core for all decoders, the last one allowed: a decoder that spins costs the service that core at most.
pub(super) fn one_core() -> Result<(), LaunchError> {
    let failed = |source| LaunchError::Limit {
        what: "one core",
        source,
    };
    let allowed = sched_getaffinity(None).map_err(|e| failed(e.into()))?;
    let last = (0..CpuSet::MAX_CPU)
        .rev()
        .find(|&core| allowed.is_set(core))
        .ok_or_else(|| failed(io::Error::other("no core is allowed")))?;
    let mut one = CpuSet::new();
    one.set(last);
    sched_setaffinity(None, &one).map_err(|e| failed(e.into()))
}

/// Memory, core dumps, file size, open files and tasks.
pub(super) fn resources() -> Result<(), LaunchError> {
    let tasks = task_limit(tasks_of(Path::new("/proc"), geteuid().as_raw())?);
    for (what, resource, value) in [
        ("the address space limit", Resource::As, MEMORY_BYTES),
        ("the core dump limit", Resource::Core, 0),
        ("the file size limit", Resource::Fsize, 0),
        ("the open file limit", Resource::Nofile, OPEN_FILES),
        ("the task limit", Resource::Nproc, tasks),
    ] {
        let limit = Rlimit {
            current: Some(value),
            maximum: Some(value),
        };
        setrlimit(resource, limit).map_err(|e| LaunchError::Limit {
            what,
            source: e.into(),
        })?;
    }
    Ok(())
}

fn task_limit(present: u64) -> u64 {
    present.saturating_add(EXTRA_TASKS)
}

/// The threads of all processes of `uid` that `proc` shows: what `RLIMIT_NPROC` counts. The limit is compared with it only when this process
/// starts a thread; the service has no such limit.
fn tasks_of(proc: &Path, uid: u32) -> Result<u64, LaunchError> {
    let failed = |source| LaunchError::Proc {
        what: "the tasks in /proc",
        source,
    };
    let mut sum = 0_u64;
    for entry in fs::read_dir(proc).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let is_process = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
        if !is_process {
            continue;
        }
        // A process that ends while it is read is no error. Any other unreadable one only makes the limit smaller.
        let Ok(status) = fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let number = |name: &str| {
            let line = status.lines().find_map(|line| line.strip_prefix(name))?;
            line.split_whitespace().next()?.parse::<u64>().ok()
        };
        if number("Uid:") == Some(u64::from(uid)) {
            sum = sum.saturating_add(number("Threads:").unwrap_or(0));
        }
    }
    if sum == 0 {
        return Err(LaunchError::NoTasks);
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(proc: &Path, name: &str, uid: u32, threads: u64) {
        let dir = proc.join(name);
        fs::create_dir(&dir).unwrap();
        let text = format!("Name:\tx\nUid:\t{uid}\t0\t0\t0\nThreads:\t{threads}\n");
        fs::write(dir.join("status"), text).unwrap();
    }

    /// The kernel compares each decoder's limit with the tasks of all of them.
    #[test]
    fn twenty_four_decoders_that_counted_at_the_same_moment_have_room() {
        let (present, each) = (500, 10);
        let limit = task_limit(present);
        assert!(present + 24 * each <= limit);
        // A decoder that was taken over is still held.
        assert!(limit <= present + 256);
    }

    #[test]
    fn only_root_is_refused() {
        assert!(matches!(refuse_root(Uid::ROOT), Err(LaunchError::Root)));
        assert!(refuse_root(Uid::from_raw(1)).is_ok());
    }

    #[test]
    fn tasks_are_the_threads_of_this_uid_only() {
        let proc = tempfile::tempdir().unwrap();
        process(proc.path(), "10", 7, 3);
        process(proc.path(), "11", 8, 100);
        process(proc.path(), "12", 7, 20);
        process(proc.path(), "self", 7, 1000);
        fs::create_dir(proc.path().join("13")).unwrap();
        assert_eq!(tasks_of(proc.path(), 7).unwrap(), 23);
    }

    #[test]
    fn an_empty_or_missing_proc_is_an_error_not_a_limit_of_64() {
        let proc = tempfile::tempdir().unwrap();
        process(proc.path(), "11", 8, 100);
        assert!(matches!(
            tasks_of(proc.path(), 7),
            Err(LaunchError::NoTasks)
        ));
        assert!(matches!(
            tasks_of(&proc.path().join("none"), 7),
            Err(LaunchError::Proc { .. })
        ));
    }
}
