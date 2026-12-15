//! #697: `common::write_executable` and `common::copy_executable` never leave a file that a later `execve` finds
//! "Text file busy" (`ExecutableFileBusy`), however many sibling threads spawn processes at the same moment. No
//! Chrome, no network: the scripts are `/bin/sh` one-liners in a private temp dir.

use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

mod common;

/// Sets the flag on drop, so the sibling loops stop when the body returns and when it panics.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Threads that fork in a loop for the duration of `f`: each fork of a sibling is the leak the helper must survive.
/// `stop` is set by a drop guard created before `f` runs, so a panic in `f` unwinds into a scope whose siblings
/// end (without it `thread::scope` waits for them forever and the gate hangs).
fn with_spawning_siblings<T>(f: impl FnOnce() -> T) -> T {
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let _ = Command::new("/bin/true").status();
                }
            });
        }
        let _guard = StopOnDrop(&stop);
        f()
    })
}

/// Runs `body` on its own thread and fails, instead of hanging, if it does not finish within
/// [`common::GUARD`] (TEST-5 (a)). A panic in `body` is re-raised here.
#[expect(clippy::panic, reason = "a test helper: a timeout must fail the test")]
fn guarded<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
        let _ = tx.send(r);
    });
    match rx.recv_timeout(common::GUARD) {
        Ok(Ok(v)) => v,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(e) => panic!(
            "the stress body did not finish within {:?}: {e}",
            common::GUARD
        ),
    }
}

/// The class, not the instance: 200 files, each written then executed at once, with six threads forking
/// meanwhile. A plain `std::fs::write` plus `set_permissions` fails this about 5% of the time (measured), a
/// write-temp-and-rename about as often.
#[test]
fn a_script_written_by_the_helper_is_never_busy_when_siblings_spawn() {
    let busy = guarded(|| {
        let dir = tempfile::tempdir().unwrap();
        with_spawning_siblings(|| {
            let mut busy = Vec::new();
            for i in 0..200 {
                let p = dir.path().join(format!("s{i}"));
                common::write_script(&p, "#!/bin/sh\nexit 0\n").unwrap();
                match Command::new(&p).status() {
                    Ok(st) => assert!(st.success(), "{p:?}: {st}"),
                    Err(e) => busy.push((i, e.kind())),
                }
            }
            busy
        })
    });
    assert!(busy.is_empty(), "exec failed for {busy:?}");
}

/// The same for a copy (`copy_executable`), which is how the sandbox gets the repository's own `gate-ui`.
#[test]
fn a_script_copied_by_the_helper_is_never_busy_when_siblings_spawn() {
    let busy = guarded(|| {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        common::write_script(&src, "#!/bin/sh\nexit 0\n").unwrap();
        with_spawning_siblings(|| {
            let mut busy = Vec::new();
            for i in 0..200 {
                let p = dir.path().join(format!("c{i}"));
                common::copy_executable(&src, &p).unwrap();
                match Command::new(&p).status() {
                    Ok(st) => assert!(st.success(), "{p:?}: {st}"),
                    Err(e) => busy.push((i, e.kind())),
                }
            }
            busy
        })
    });
    assert!(busy.is_empty(), "exec failed for {busy:?}");
}

#[test]
fn the_helper_writes_the_bytes_with_mode_0755_and_creates_parents() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a/b/script");
    common::write_executable(&p, b"#!/bin/sh\nexit 7\n").unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"#!/bin/sh\nexit 7\n");
    assert_eq!(
        std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(Command::new(&p).status().unwrap().code(), Some(7));
    let q = dir.path().join("copy");
    common::copy_executable(&p, &q).unwrap();
    assert_eq!(std::fs::read(&q).unwrap(), b"#!/bin/sh\nexit 7\n");
    assert_eq!(
        std::fs::metadata(&q).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

/// A failed write is an error naming the file, not a silent success: a destination below a regular file, a
/// destination that is a directory, and a copy of a missing source.
#[test]
fn a_failed_write_or_copy_is_an_error_naming_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("plain");
    std::fs::write(&file, "x").unwrap();
    let below = file.join("child");
    let e = common::write_executable(&below, b"x").unwrap_err();
    assert!(e.to_string().contains("plain"), "{e}");
    assert_ne!(e.kind(), std::io::ErrorKind::Other, "{e:?}");
    // The parent exists and the destination is a directory: the child's `cat >` is what fails.
    let e = common::write_executable(dir.path(), b"x").unwrap_err();
    assert!(e.to_string().contains("writing"), "{e}");
    let missing = dir.path().join("missing");
    let e = common::copy_executable(&missing, &dir.path().join("out")).unwrap_err();
    assert!(e.to_string().contains("missing"), "{e}");
    assert!(!dir.path().join("out").exists());
}

/// A start failure is reported with its `io::ErrorKind` in the panic message (not a bare `unwrap`).
#[test]
#[should_panic(expected = "kind NotFound")]
fn run_output_names_the_error_kind_of_a_failed_start() {
    let _ = common::run_output(&mut Command::new("/nonexistent/wl-697-no-such-program"));
}

/// #697 adversary r1: a panic in the stress body must come back as a panic, not a hang (TEST-5). The guard thread
/// bounds it at 30 s here; with the drop guard it ends in milliseconds.
#[test]
fn adv697_a_panic_inside_the_stress_body_fails_instead_of_hanging() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(|| {
            with_spawning_siblings(|| panic!("simulated helper failure"))
        });
        let _ = tx.send(r.is_err());
    });
    let got = rx.recv_timeout(std::time::Duration::from_secs(30));
    assert_eq!(
        got,
        Ok(true),
        "with_spawning_siblings hung after its body panicked"
    );
}
