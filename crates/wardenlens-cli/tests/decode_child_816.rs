//! `wardenlens decode-child` for real: the sandbox of ADR 0017 section 2 around small static programs.
//!
//! The sandbox needs Linux 6.12 with Landlock. Where the **kernel** lacks it, these tests check instead that the launcher refuses to start the
//! program, print `SKIPPED` with the reason, and pass; with `WARDENLENS_REQUIRE_SANDBOX=1` they fail. The kernel is asked directly, so a launcher
//! that wrongly refuses is a failure on every kernel that has Landlock ABI 6. The same holds for a C compiler that cannot link statically.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    reason = "test code: helpers outside #[test] fns; panics are failures"
)]

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use wardenlens_core::live::{LiveEndReason, LiveFragment, LiveInit, LiveItem, LiveSubscription};
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{DECODER_ARGS, DecodeEnd, DecoderCommand, DecoderEvent, supervise};

const GUARD: std::time::Duration = std::time::Duration::from_secs(60);
const BINARY: &str = env!("CARGO_BIN_EXE_wardenlens");

/// Killed and reaped on every way out of a test.
struct Guarded(Child);

impl Drop for Guarded {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn required() -> bool {
    std::env::var_os("WARDENLENS_REQUIRE_SANDBOX").is_some_and(|v| v == "1")
}

fn skip(reason: &str) {
    assert!(!required(), "WARDENLENS_REQUIRE_SANDBOX=1, but {reason}");
    eprintln!("SKIPPED: {reason}");
}

/// Why this machine cannot have the sandbox, asked without the code under test.
fn missing_here() -> Option<String> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let release = read("/proc/sys/kernel/osrelease");
    let mut numbers = release.split(['.', '-']).map(|n| n.trim().parse::<u32>());
    let version = match (numbers.next(), numbers.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor),
        _ => (0, 0),
    };
    if version < (6, 12) {
        return Some(format!("linux {} has no landlock abi 6", release.trim()));
    }
    // Not mounted in some containers: then the launcher must work, or the test says so.
    let modules = read("/sys/kernel/security/lsm");
    if !modules.is_empty() && !modules.contains("landlock") {
        return Some(format!("landlock is not enabled ({})", modules.trim()));
    }
    if rustix::process::geteuid().is_root() {
        return Some("root is refused by design".to_owned());
    }
    None
}

struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let lab = Self { dir };
        // The test runner may leave descriptors open; the launcher refuses them, so they are closed here.
        lab.script(
            "launcher",
            &format!("for f in /proc/$$/fd/*; do n=${{f##*/}}; [ $n -gt 2 ] && [ $n -ne 255 ] && eval \"exec $n>&-\"; done\nexec '{BINARY}' \"$@\""),
        );
        lab
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Written by a child process: see #697.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.path(name);
        let mut child = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        write!(stdin, "#!/bin/bash\n{body}\n").unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
        path
    }

    /// A static program from `tests/decode_child`, or `None` where the compiler cannot make one.
    fn compile(&self, source: &str) -> Option<PathBuf> {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/decode_child")
            .join(source);
        let to = self.path(source.trim_end_matches(".c"));
        let cc = |from: &Path, to: &Path| {
            Command::new("cc")
                .args(["-static", "-O1", "-pthread", "-o"])
                .args([to, from])
                .output()
        };
        // Only a compiler that cannot do this at all is a reason to skip; a mistake in `source` is a failure.
        let empty = self.path("empty.c");
        std::fs::write(&empty, "int main(void) { return 0; }\n").unwrap();
        let out = cc(&empty, &self.path("empty"));
        match out {
            Ok(o) if o.status.success() => {
                let out = cc(&from, &to).unwrap();
                let text = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success(), "{source}: {text}");
                Some(to)
            }
            Ok(o) => {
                let text = String::from_utf8_lossy(&o.stderr);
                skip(&format!("cc cannot link statically: {text}"));
                None
            }
            Err(e) => {
                skip(&format!("there is no C compiler: {e}"));
                None
            }
        }
    }

    fn launcher(&self) -> Command {
        let mut command = Command::new(self.path("launcher"));
        command.stdin(Stdio::null());
        command
    }

    fn decode_child(&self, program: &Path) -> Output {
        self.launcher()
            .arg("decode-child")
            .arg(program)
            .output()
            .unwrap()
    }

    /// True if the sandbox works here. Otherwise the launcher must have refused to start `program`.
    fn has_sandbox(&self, program: &Path) -> bool {
        let Some(reason) = missing_here() else {
            return true;
        };
        let out = self.decode_child(program);
        assert_refused(&out, 120, "decode-child: sandbox unavailable: ");
        skip(&reason);
        false
    }
}

fn assert_refused(out: &Output, code: i32, start: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(code), "{stderr}");
    assert!(stderr.starts_with(start), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(out.stdout.is_empty(), "something ran");
}

/// Every attempt of the probe, and what it found. The victim stands for the service.
#[test]
fn a_decoder_that_was_taken_over_reaches_nothing() {
    let lab = Lab::new();
    let Some(probe) = lab.compile("probe.c") else {
        return;
    };
    if !lab.has_sandbox(&probe) {
        return;
    }
    let file = lab.path("key");
    std::fs::write(&file, "secret").unwrap();
    let victim = Guarded(Command::new("/bin/sleep").arg("600").spawn().unwrap());
    let mut child = Guarded(
        lab.launcher()
            .arg("decode-child")
            .arg(&probe)
            .env("SECRET", "x")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = child.0.stdin.take().unwrap();
    // Another static program, which would end at once.
    let other = lab.path("empty");
    assert!(Command::new(&other).status().unwrap().success());
    let (key, other) = (file.display(), other.display());
    writeln!(stdin, "{key} {other} {}", victim.0.id()).unwrap();
    let mut stdout = child.0.stdout.take().unwrap();
    // A hang guard only (TEST-5 (a)): the probe takes well under a second.
    let (_alive, watched) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if watched.recv_timeout(GUARD) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("the probe took over {GUARD:?}");
            std::process::abort();
        }
    });
    let mut text = Vec::new();
    let mut chunk = [0_u8; 4096];
    while !text.ends_with(b"done\n") {
        let n = stdout.read(&mut chunk).unwrap();
        assert!(n > 0, "it ended early:\n{}", String::from_utf8_lossy(&text));
        text.extend_from_slice(chunk.get(..n).unwrap());
    }
    // `exec` keeps the process id. Field 19 of stat(5) is the priority; the names in field 2 have no space.
    let nice = |process: &str, name: &str| -> i32 {
        let stat = std::fs::read_to_string(format!("/proc/{process}/stat")).unwrap();
        assert!(stat.contains(name), "{stat}");
        stat.split(' ').nth(18).unwrap().parse().unwrap()
    };
    // The tests may run with a low priority themselves.
    let expected = (nice("self", "(decode_child") + 15).min(19);
    assert_eq!(nice(&child.0.id().to_string(), "(probe)"), expected);
    drop(stdin);
    assert!(child.0.wait().unwrap().success());

    let text = String::from_utf8(text).unwrap();
    let allowed: Vec<_> = text.lines().filter(|l| l.starts_with("ALLOWED")).collect();
    assert!(allowed.is_empty(), "{allowed:#?}");
    let refused = text.lines().filter(|l| l.starts_with("refused")).count();
    assert_eq!(refused, 42, "{text}");
    let facts: BTreeMap<_, _> = text.lines().filter_map(|l| l.split_once(" = ")).collect();
    let args = DECODER_ARGS.join(" ");
    for (name, want) in [
        ("RLIMIT_AS", "536870912 536870912"),
        ("RLIMIT_CORE", "0 0"),
        ("RLIMIT_FSIZE", "0 0"),
        ("RLIMIT_NOFILE", "16 16"),
        ("clone3 errno", "38"),
        ("environment", "0"),
        ("arguments", args.as_str()),
        ("thread", "0"),
        ("cores", "1"),
    ] {
        assert_eq!(facts.get(name), Some(&want), "{name}\n{text}");
    }
    let tasks = facts["RLIMIT_NPROC"].split_once(' ').unwrap();
    assert_eq!(tasks.0, tasks.1);
    // How many threads fit depends on what else this user runs; that there is a limit of its own does not.
    let limit: u64 = tasks.0.parse().unwrap();
    let limits = std::fs::read_to_string("/proc/self/limits").unwrap();
    let inherited = limits
        .lines()
        .find_map(|l| l.strip_prefix("Max processes")?.split_whitespace().next());
    let inherited = inherited.unwrap().parse().unwrap_or(u64::MAX);
    assert!(limit > 256 && limit < inherited, "{limit} of {inherited}");
}

#[test]
fn a_missing_program_is_told_apart_from_a_missing_sandbox() {
    let lab = Lab::new();
    let missing = lab.path("none");
    if lab.has_sandbox(&missing) {
        let out = lab.decode_child(&missing);
        assert_refused(&out, 121, "decode-child: program missing: ");
    }
}

/// A script needs its interpreter, which is a second file.
#[test]
fn a_program_that_needs_another_file_is_not_executed() {
    let lab = Lab::new();
    let script = lab.script("script", "echo ran");
    if lab.has_sandbox(&script) {
        let out = lab.decode_child(&script);
        assert_refused(&out, 122, "decode-child: not executed: ");
    }
}

#[test]
fn an_open_descriptor_is_refused() {
    let lab = Lab::new();
    let marker = lab.script("program", "echo ran");
    let leak = lab.script("leak", &format!("exec 7</dev/null\nexec '{BINARY}' \"$@\""));
    let out = Command::new(leak)
        .arg("decode-child")
        .arg(marker)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_refused(&out, 120, "decode-child: sandbox unavailable: ");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !rustix::process::geteuid().is_root() {
        assert!(stderr.contains("descriptors above 2"), "{stderr}");
    }
}

#[test]
fn root_is_refused() {
    let lab = Lab::new();
    let root = |program: &Path, args: &[&str]| {
        Command::new("unshare")
            .arg("--map-root-user")
            .arg(program)
            .args(args)
            .stdin(Stdio::null())
            .output()
    };
    if !root(Path::new("/bin/true"), &[]).is_ok_and(|o| o.status.success()) {
        // Not `skip`: this says nothing about the sandbox. The rule itself has a unit test in `wardenlens-decode`.
        eprintln!("SKIPPED: this user cannot make a user namespace to be root in");
        return;
    }
    let out = root(&lab.path("launcher"), &["decode-child", "/bin/true"]).unwrap();
    assert_refused(&out, 120, "decode-child: sandbox unavailable: ");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("root"), "{stderr}");
}

#[test]
fn only_one_absolute_path_is_accepted() {
    let lab = Lab::new();
    for args in [&[][..], &["true"], &["./true"], &[""], &["/bin/true", "-x"]] {
        let out = lab
            .launcher()
            .arg("decode-child")
            .args(args)
            .output()
            .unwrap();
        assert_refused(&out, 122, "decode-child: not executed: ");
    }
}

/// Internal: not in the help, not behind the global flags, and it reads no configuration.
#[test]
fn it_is_no_command_for_people() {
    let lab = Lab::new();
    let help = lab.launcher().arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(!String::from_utf8_lossy(&help.stdout).contains("decode"));
    let out = lab
        .launcher()
        .args(["--log-format", "text", "decode-child", "/bin/true"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let missing = lab.path("none");
    let with_config = lab
        .launcher()
        .arg("decode-child")
        .arg("x")
        .env("WARDENLENS_CONFIG", missing)
        .output()
        .unwrap();
    assert_refused(&with_config, 122, "decode-child: not executed: ");
}

struct Still;

impl MonotonicClock for Still {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(5)
    }
}

/// Three fragments of 100 bytes, then the end.
struct Video {
    init: LiveInit,
    left: u64,
}

impl LiveSubscription for Video {
    fn init(&self) -> &LiveInit {
        &self.init
    }

    fn next(&mut self) -> impl Future<Output = LiveItem> + Send {
        std::future::ready(match self.left.checked_sub(1) {
            None => LiveItem::End(LiveEndReason::Shutdown),
            Some(left) => {
                self.left = left;
                let (at, bytes) = ((2 - left) * 18_000, vec![0_u8; 100].into());
                LiveItem::Fragment(LiveFragment::new(0, at, 18_000, true, bytes))
            }
        })
    }
}

async fn supervised(lab: &Lab, program: &Path) -> (Vec<u8>, DecodeEnd) {
    let command = DecoderCommand::new(lab.path("launcher"), program).unwrap();
    let (mut decoder, work) = supervise(command, Still, || async {
        Ok(Video {
            init: LiveInit::new(String::new(), Vec::new().into(), 1, 1),
            left: 3,
        })
    });
    let work = tokio::spawn(work);
    let mut seen = Vec::new();
    let end = loop {
        let event = tokio::time::timeout(GUARD, decoder.next());
        match event.await.expect("a hang").expect("an event") {
            DecoderEvent::Frame(frame) => seen.push(*frame.luma().last().unwrap()),
            DecoderEvent::Ended(ended) => break ended.cause,
            other => panic!("{other:?}"),
        }
    };
    drop(decoder);
    work.await.unwrap();
    (seen, end)
}

/// Both halves together: the supervisor, the real launcher, the sandbox and a decoder in it.
#[tokio::test]
async fn frames_come_through_the_sandbox() {
    let lab = Lab::new();
    let Some(program) = lab.compile("frames.c") else {
        return;
    };
    let (seen, end) = supervised(&lab, &program).await;
    if let Some(reason) = missing_here() {
        assert!(matches!(end, DecodeEnd::SandboxUnavailable), "{end:?}");
        assert_eq!(seen, [0_u8; 0]);
        skip(&reason);
        return;
    }
    assert_eq!(seen, b"ABC");
    assert!(
        matches!(end, DecodeEnd::InputEnded(LiveEndReason::Shutdown)),
        "{end:?}"
    );
    let (seen, end) = supervised(&lab, &lab.path("none")).await;
    assert_eq!(seen, [0_u8; 0]);
    assert!(matches!(end, DecodeEnd::ProgramMissing), "{end:?}");
}
