//! Adversary round 1 for #473: the e2e step's summary guard (`scripts/libtest-guard`), the gate-ui step's environment
//! and the fixture script (`fixtures/generate.sh`). No Chrome, no ffmpeg: every tool is a fake in a temporary
//! directory, and the scripts under test are the repository's own files.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)
}

fn write_exe(path: &Path, text: &str) -> std::io::Result<()> {
    write(path, text.as_bytes())?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

/// Runs the real guard on a canned capture and count file.
fn guard(status: &str, count: &[u8], capture: &[u8]) -> std::io::Result<Output> {
    let dir = tempfile::tempdir()?;
    let count_file = dir.path().join("expected-tests.txt");
    let capture_file = dir.path().join("capture");
    write(&count_file, count)?;
    write(&capture_file, capture)?;
    Command::new("bash")
        .arg(root().join("scripts/libtest-guard"))
        .arg(status)
        .arg(&count_file)
        .arg(&capture_file)
        .output()
}

const OK_300: &[u8] = b"running 300 tests\ntest result: ok. 300 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n";
const OK_299: &[u8] = b"running 299 tests\ntest result: ok. 299 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n";

/// Control: the honest capture passes.
#[test]
fn the_honest_capture_passes() {
    let out = guard("0", b"300\n", OK_300).unwrap();
    assert!(out.status.success(), "{out:?}");
}

/// Rule 4 says the count file holds a positive decimal integer and the sum must EQUAL it. Bash arithmetic wraps at
/// 2^64, so 2^64 + 300 compares equal to 300 (and 2^64 + 299 to a run that lost a test).
#[test]
fn a_count_that_wraps_past_u64_does_not_equal_the_sum() {
    for (count, capture) in [
        (&b"18446744073709551916\n"[..], OK_300),
        (&b"18446744073709551915\n"[..], OK_299),
    ] {
        let out = guard("0", count, capture).unwrap();
        assert!(
            !out.status.success(),
            "count {:?} accepted: {}{}",
            String::from_utf8_lossy(count),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Every hostile shape of the capture fails closed.
#[test]
fn hostile_captures_fail_closed() {
    let cases: &[(&str, &[u8])] = &[
        ("CRLF", b"running 300 tests\r\ntest result: ok. 300 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\r\n"),
        ("colour on ok", b"running 300 tests\ntest result: \x1b[32mok\x1b[0m. 300 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"),
        ("a child's partial line glued to the result", b"running 300 tests\n[1:ERROR] chrometest result: ok. 300 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"),
        ("a stray running line from a child process", b"running 300 tests\nrunning 1 test\ntest result: ok. 300 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"),
        ("a summary in a NUL-split line", b"running 300 tests\0\ntest result: ok. 300 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"),
        ("an empty capture", b""),
        ("one failure hidden in the second binary", b"running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\nrunning 300 tests\ntest result: FAILED. 299 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"),
        ("passed spelled with a sign", b"running 300 tests\ntest result: ok. +300 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n"),
    ];
    for (name, capture) in cases {
        let out = guard("0", b"300\n", capture).unwrap();
        assert!(!out.status.success(), "{name}: accepted");
    }
}

/// The count file must be exactly one positive decimal line.
#[test]
fn malformed_count_files_fail() {
    for count in [
        &b" 300\n"[..],
        b"300 \n",
        b"+300\n",
        b"0300\n",
        b"300\r\n",
        b"3\x0000\n",
        b"\xef\xbb\xbf300\n",
        b"300\n\n",
        b"9223372036854775808\n",
        b"0\n",
        b"-300\n",
    ] {
        let out = guard("0", count, OK_300).unwrap();
        assert!(
            !out.status.success(),
            "{:?} accepted",
            String::from_utf8_lossy(count)
        );
    }
}

/// `scripts/gate-ui` with fake tools (as `scripts/tests/gate-ui.test.sh` builds them); returns the fake cargo's log.
fn gate_ui_env_log(extra_env: &[(&str, &str)]) -> std::io::Result<(String, Output)> {
    let tmp = tempfile::tempdir()?;
    let t = tmp.path();
    let sb = t.join("tree");
    for d in [
        "tree/scripts",
        "tree/crates/wardenlens-e2e",
        "bin",
        "libdir",
    ] {
        std::fs::create_dir_all(t.join(d))?;
    }
    std::fs::copy(root().join("scripts/gate-ui"), sb.join("scripts/gate-ui"))?;
    std::fs::copy(
        root().join("scripts/libtest-guard"),
        sb.join("scripts/libtest-guard"),
    )?;
    std::fs::copy(
        root().join("rust-toolchain.toml"),
        sb.join("rust-toolchain.toml"),
    )?;
    write(&sb.join("crates/wardenlens-e2e/expected-tests.txt"), b"1\n")?;
    write(&t.join("libdir/libstd-0123456789abcdef.rlib"), b"")?;
    write_exe(
        &sb.join("scripts/ui-build"),
        "#!/usr/bin/env bash\nexit 0\n",
    )?;
    write_exe(
        &t.join("bin/rustc"),
        "#!/usr/bin/env bash\necho \"$FAKE_LIBDIR\"\n",
    )?;
    write_exe(
        &t.join("bin/cargo"),
        "#!/usr/bin/env bash\nif [[ $* == *wardenlens-e2e* ]]; then printf 'bless=%s\\n' \"${WARDENLENS_BLESS-unset}\" >>\"$FAKE_LOG\"; echo 'running 1 test'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s'; fi\nexit 0\n",
    )?;
    let log = t.join("log");
    let path = format!(
        "{}:{}",
        t.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = Command::new(sb.join("scripts/gate-ui"));
    cmd.env("PATH", path)
        .env("HOME", t)
        .env("FAKE_LOG", &log)
        .env("FAKE_LIBDIR", t.join("libdir"))
        .env_remove("WARDENLENS_BLESS");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    // A refusal (gate-ui exits 1 before any cargo runs) leaves no log: that is "nothing reached the e2e cargo".
    let out = cmd.output()?;
    Ok((std::fs::read_to_string(log).unwrap_or_default(), out))
}

/// ADR 0011 section 9: "no environment variable that turns the e2e step off". `WARDENLENS_BLESS=1` makes every
/// screenshot comparison a rewrite of the baseline (section 6), so a caller's bless reaching the e2e cargo turns the
/// screenshot checks into passes; gate-ui sets its own `WARDENLENS_REQUIRE_BROWSER` and bundle path but does not clear this one.
#[test]
fn a_callers_bless_does_not_reach_the_gate_e2e_run() {
    let (control, out) = gate_ui_env_log(&[]).unwrap();
    assert_eq!(control.trim(), "bless=unset");
    assert!(out.status.success(), "{out:?}");
    let (log, out) = gate_ui_env_log(&[("WARDENLENS_BLESS", "1")]).unwrap();
    assert!(
        !log.contains("bless=1"),
        "the e2e cargo saw WARDENLENS_BLESS=1: {log}"
    );
    // The refusal itself is observed (an empty log alone would also be a gate-ui that never got as far as cargo).
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("gate-ui: WARDENLENS_BLESS is set"),
        "{out:?}"
    );
}

/// generate.sh "never overwrites the committed files" (README, ADR 0011 section 8 amendment). The output directory
/// is checked, but not what is already in it: a name there that links to a committed fixture is written through.
#[test]
fn generate_never_writes_through_a_link_to_a_committed_fixture() {
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    // A copy of the script in a stand-in fixtures directory with a stand-in committed file.
    let fixtures = t.join("fixtures");
    std::fs::create_dir_all(&fixtures).unwrap();
    std::fs::create_dir_all(t.join("bin")).unwrap();
    std::fs::create_dir_all(t.join("out")).unwrap();
    std::fs::copy(
        root().join("crates/wardenlens-e2e/fixtures/generate.sh"),
        fixtures.join("generate.sh"),
    )
    .unwrap();
    let committed = fixtures.join("testpattern-320x180.mp4");
    write(&committed, b"COMMITTED").unwrap();
    std::os::unix::fs::symlink(&committed, t.join("out/testpattern-320x180.mp4")).unwrap();
    // Like ffmpeg -y: open the last argument for writing (O_TRUNC, following links) and write the encode.
    write_exe(
        &t.join("bin/ffmpeg"),
        "#!/usr/bin/env bash\nfor a; do last=$a; done\nprintf 'NEW ENCODE' >\"$last\"\n",
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        t.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let _out = Command::new("bash")
        .arg(fixtures.join("generate.sh"))
        .arg(t.join("out"))
        .env("PATH", path)
        .output()
        .unwrap();
    assert_eq!(
        std::fs::read(&committed).unwrap(),
        b"COMMITTED",
        "the committed fixture was overwritten through a link in the output directory"
    );
}

/// The fixtures directory reached through a symlinked parent is still refused.
#[test]
fn generate_refuses_the_fixtures_directory_through_a_link() {
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let fixtures = t.join("fixtures");
    std::fs::create_dir_all(&fixtures).unwrap();
    std::fs::create_dir_all(t.join("bin")).unwrap();
    std::fs::copy(
        root().join("crates/wardenlens-e2e/fixtures/generate.sh"),
        fixtures.join("generate.sh"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&fixtures, t.join("alias")).unwrap();
    write_exe(
        &t.join("bin/ffmpeg"),
        "#!/usr/bin/env bash\nfor a; do last=$a; done\nprintf 'NEW ENCODE' >\"$last\"\n",
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        t.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("bash")
        .arg(fixtures.join("generate.sh"))
        .arg(t.join("alias/."))
        .env("PATH", path)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(!fixtures.join("testpattern-320x180.mp4").exists());
}
