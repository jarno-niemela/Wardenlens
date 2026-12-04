//! Unit tests of `launch`.

use super::*;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;

fn hostile_parent() -> BTreeMap<String, String> {
    [
        ("PATH", "/usr/bin:/bin"),
        ("TZ", "Pacific/Auckland"),
        ("LANG", "fi_FI.UTF-8"),
        ("LC_ALL", "fi_FI.UTF-8"),
        ("LANGUAGE", "fi"),
        ("http_proxy", "http://127.0.0.1:3128"),
        ("https_proxy", "http://127.0.0.1:3128"),
        ("all_proxy", "http://127.0.0.1:3128"),
        ("HTTP_PROXY", "http://127.0.0.1:3128"),
        ("DISPLAY", ":0"),
        ("XDG_CONFIG_HOME", "/home/real/.config"),
        ("HOME", "/home/real"),
        ("TMPDIR", "/home/real/tmp"),
        ("FONTCONFIG_FILE", "/home/real/fonts.conf"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect()
}

fn fake_dir() -> BrowserDir {
    BrowserDir::at("/tmp/wl-e2e-1234-abcdefgh".into())
}

#[test]
fn env_key_set_is_exactly_the_allow_list() {
    let env = chrome_env(&hostile_parent(), &fake_dir());
    let keys: Vec<&str> = env.keys().map(String::as_str).collect();
    let mut want = ENV_KEYS.to_vec();
    want.sort_unstable();
    assert_eq!(keys, want);
}

#[test]
fn env_values_are_pinned_and_never_copied_but_for_path() {
    let env = chrome_env(&hostile_parent(), &fake_dir());
    assert_eq!(env["PATH"], "/usr/bin:/bin");
    assert_eq!(env["TZ"], "UTC");
    assert_eq!(env["HOME"], "/tmp/wl-e2e-1234-abcdefgh/profile");
    assert_eq!(env["TMPDIR"], "/tmp/wl-e2e-1234-abcdefgh/tmp");
    assert_eq!(
        env["FONTCONFIG_FILE"],
        "/tmp/wl-e2e-1234-abcdefgh/fonts.conf"
    );
    for key in ["HOME", "TMPDIR", "FONTCONFIG_FILE"] {
        assert!(env[key].starts_with("/tmp/wl-e2e-1234-abcdefgh/"), "{key}");
    }
}

#[test]
fn env_without_a_parent_path_has_no_path_rather_than_a_guess() {
    let env = chrome_env(&BTreeMap::new(), &fake_dir());
    assert!(!env.contains_key("PATH"));
    assert_eq!(env["TZ"], "UTC");
}

#[test]
fn command_is_the_constant_script_with_path_and_args_as_positional_parameters() {
    let cmd = chrome_command(
        Path::new(SHELL),
        Path::new("/opt/a b;c/chrome"),
        &fake_dir(),
        &hostile_parent(),
    )
    .unwrap();
    assert_eq!(cmd.get_program(), SHELL);
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(args[0], "-c");
    assert_eq!(
        args[1], SCRIPT,
        "the script is the constant, nothing is spliced into it"
    );
    assert_eq!(args[2], "/opt/a b;c/chrome");
    let rest: Vec<String> = args[3..]
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        rest,
        chrome_args(Path::new("/tmp/wl-e2e-1234-abcdefgh/profile")).unwrap()
    );
    assert_eq!(SCRIPT, "exec \"$0\" \"$@\" 3<&0 4>&1 </dev/null >/dev/null");
}

#[test]
fn command_environment_is_the_allow_list_and_nothing_else() {
    let cmd = chrome_command(
        Path::new(SHELL),
        Path::new("/x/chrome"),
        &fake_dir(),
        &hostile_parent(),
    )
    .unwrap();
    let envs: BTreeMap<String, Option<String>> = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    let keys: Vec<&str> = envs.keys().map(String::as_str).collect();
    let mut want = ENV_KEYS.to_vec();
    want.sort_unstable();
    assert_eq!(keys, want);
    assert!(
        envs.values().all(Option::is_some),
        "no variable is merely removed"
    );
}

// ---- a real child: a stand-in for Chrome ----

fn stand_in(dir: &Path, name: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    // Dumps its arguments and environment under TMPDIR, then echoes one line from fd 3 to fd 4.
    std::fs::write(
        &p,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$TMPDIR/args.txt\"\n/usr/bin/env > \"$TMPDIR/env.txt\"\nread line <&3\necho \"got:$line\" >&4\necho 'to stderr' >&2\n",
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[test]
fn a_stand_in_with_a_space_and_a_semicolon_in_its_path_runs_with_its_arguments_intact() {
    let base = tempfile::tempdir().unwrap();
    let odd = base.path().join("a b;c");
    std::fs::create_dir(&odd).unwrap();
    let chrome = stand_in(&odd, "chrome \"x\"");
    let dir = BrowserDir::create(base.path()).unwrap();
    let Spawned {
        mut child,
        mut stdin,
        stdout,
        mut stderr,
        ..
    } = spawn_chrome(&chrome, &dir, &hostile_parent()).unwrap();

    // fd 3 is the child's stdin pipe and fd 4 its stdout pipe.
    stdin.write_all(b"ping\n").unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    assert_eq!(line, "got:ping\n");
    let mut err = String::new();
    stderr.read_to_string(&mut err).unwrap();
    assert_eq!(err, "to stderr\n", "fd 2 stays Chrome's stderr");
    assert!(child.wait().unwrap().success());

    let got = std::fs::read_to_string(dir.tmp.join("args.txt")).unwrap();
    let want = chrome_args(&dir.profile).unwrap().join("\n") + "\n";
    assert_eq!(got, want, "every argument arrived intact and in order");

    let env = std::fs::read_to_string(dir.tmp.join("env.txt")).unwrap();
    let mut keys: Vec<&str> = env
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    // The shell adds PWD (and may add SHLVL, OLDPWD, _): the allow-list is what *we* pass.
    keys.retain(|k| !["PWD", "SHLVL", "OLDPWD", "_"].contains(k));
    keys.sort_unstable();
    let mut want = ENV_KEYS.to_vec();
    want.sort_unstable();
    assert_eq!(
        keys, want,
        "the parent's LANG, proxies and DISPLAY did not reach the child"
    );
    assert!(env.contains("TZ=UTC\n"));
    dir.remove().unwrap();
}

#[test]
fn a_missing_chrome_is_a_shell_failure_the_caller_sees_as_early_exit_not_a_spawn_error() {
    // /bin/sh starts; `exec` of a missing file fails inside it. The harness reports that through the
    // exit status and stderr tail (the early-exit message), which this test pins at the source.
    let base = tempfile::tempdir().unwrap();
    let dir = BrowserDir::create(base.path()).unwrap();
    let Spawned {
        mut child,
        mut stderr,
        ..
    } = spawn_chrome(Path::new("/nonexistent/chrome"), &dir, &BTreeMap::new()).unwrap();
    let mut err = String::new();
    stderr.read_to_string(&mut err).unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(err.contains("/nonexistent/chrome"), "{err}");
    dir.remove().unwrap();
}

#[test]
fn a_shell_that_cannot_start_is_a_spawn_error_naming_the_chrome_path_and_the_os_cause() {
    let base = tempfile::tempdir().unwrap();
    let dir = BrowserDir::create(base.path()).unwrap();
    let err = spawn_with_shell(
        Path::new("/nonexistent/sh"),
        Path::new("/opt/chrome"),
        &dir,
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(&err, Error::Spawn { path, source }
            if path == Path::new("/opt/chrome") && source.kind() == io::ErrorKind::NotFound),
        "{err}"
    );
    assert!(err.to_string().contains("/opt/chrome"), "{err}");
    dir.remove().unwrap();
}

#[test]
fn the_kill_handle_kills_a_running_child_and_is_harmless_after_it_was_reaped() {
    let base = tempfile::tempdir().unwrap();
    let dir = BrowserDir::create(base.path()).unwrap();
    let sleeper = base.path().join("sleeper");
    std::fs::write(&sleeper, "#!/bin/sh\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(&sleeper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let Spawned {
        mut child, killer, ..
    } = spawn_chrome(&sleeper, &dir, &BTreeMap::new()).unwrap();
    killer.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
    assert_eq!(status.signal(), Some(9));
    killer.kill().unwrap(); // already reaped: ESRCH is success
    dir.remove().unwrap();
}

/// The kill takes the whole process group: a child the stand-in Chrome started (a renderer, say) dies with
/// it, and a process that left the group (`setsid`, as the teardown test's helper does) does not.
#[test]
fn the_kill_takes_every_process_of_the_group_and_not_one_that_left_it() {
    let base = tempfile::tempdir().unwrap();
    let dir = BrowserDir::create(base.path()).unwrap();
    let records = base.path().join("pids");
    let ready = base.path().join("ready");
    let chrome = base.path().join("fake-chrome");
    std::fs::write(
        &chrome,
        format!(
            "#!/bin/sh\nsleep 60 &\necho $! > '{r}.member'\nsetsid sh -c 'echo $$ > \"$1\"; exec sleep 60' sh '{r}.escaped' &\ntouch '{ready}'\nexec sleep 60\n",
            r = records.display(),
            ready = ready.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&chrome, std::fs::Permissions::from_mode(0o755)).unwrap();
    let Spawned {
        mut child, killer, ..
    } = spawn_chrome(&chrome, &dir, &BTreeMap::new()).unwrap();
    // A hang guard, not a sleep: the script touches `ready` after it recorded the member pid, and the
    // escapee writes its own pid file **after** its `setsid()` (the parent's `$!` is known earlier), so
    // a non-empty `.escaped` means it already left the group.
    let escaped_file = format!("{}.escaped", records.display());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !(ready.exists()
        && std::fs::read_to_string(&escaped_file).is_ok_and(|t| t.trim().parse::<u32>().is_ok()))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the stand-in never became ready"
        );
        std::thread::yield_now();
    }
    let pid_of = |suffix: &str| -> u32 {
        std::fs::read_to_string(format!("{}.{suffix}", records.display()))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    let (member, escaped) = (pid_of("member"), pid_of("escaped"));
    let alive = |pid: u32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
            !s.rsplit(')')
                .next()
                .unwrap_or("")
                .trim_start()
                .starts_with('Z')
        })
    };
    assert!(alive(member) && alive(escaped));
    killer.kill().unwrap();
    child.wait().unwrap();
    // The signal is delivered by the kernel before `kill` returns; the member only needs to be reaped by
    // its adoptive parent: wait for it under a hang guard.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while alive(member) {
        assert!(
            std::time::Instant::now() < deadline,
            "a member of the group survived the kill"
        );
        std::thread::yield_now();
    }
    assert!(
        alive(escaped),
        "a process that left the group was killed too"
    );
    // Clean up the escapee (ours, by pid).
    let _killed = std::process::Command::new("kill")
        .arg(escaped.to_string())
        .status();
    dir.remove().unwrap();
}

/// A child that is already reaped is success, and its group is not signalled (the id may be reused).
#[test]
fn killing_after_the_reap_signals_nobody_and_is_success() {
    let base = tempfile::tempdir().unwrap();
    let dir = BrowserDir::create(base.path()).unwrap();
    let quick = base.path().join("quick");
    std::fs::write(&quick, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&quick, std::fs::Permissions::from_mode(0o755)).unwrap();
    let Spawned {
        mut child, killer, ..
    } = spawn_chrome(&quick, &dir, &BTreeMap::new()).unwrap();
    child.wait().unwrap();
    for _ in 0..3 {
        killer.kill().unwrap();
    }
    dir.remove().unwrap();
}
