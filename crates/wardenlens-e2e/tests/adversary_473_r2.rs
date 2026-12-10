//! Adversary round 2 for #473: the gate-ui refusal against cargo-level inputs, and the fixture script's self-location. No Chrome, no ffmpeg: every tool except a real `cargo` on a toy crate is a fake in a
//! temporary directory, and the scripts under test are the repository's own files (copied).

#![expect(
    clippy::unwrap_used,
    clippy::too_many_lines,
    reason = "helpers outside #[test] fns build the sandbox; clippy.toml's in-test allowances do not reach them"
)]

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(bytes).unwrap();
}

fn write_exe(path: &Path, text: &str) {
    write(path, text.as_bytes());
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The real cargo of this toolchain (the binary, not the rustup proxy) and the rustc beside it.
fn real_cargo_and_rustc() -> (PathBuf, PathBuf) {
    let cargo =
        std::env::var_os("CARGO").map_or_else(|| PathBuf::from(env!("CARGO")), PathBuf::from);
    let rustc = cargo.with_file_name("rustc");
    (cargo, rustc)
}

/// A sandbox `tree` (gate-ui, libtest-guard, a fake ui-build, a toy `wardenlens-e2e` with ONE ignored test that records
/// the `WARDENLENS_BLESS` it sees and, when it is `1`, rewrites a baseline as a bless would, with no marker check of its own: gate-ui's
/// tree check (layer b) is what is observed here; layer (a), the marker, is the real crate's own unit-tested refusal) under `parent`. Fake `cargo` runs nothing but the e2e step, which it hands to the REAL
/// cargo, so cargo's own configuration handling is what is tested. Returns (gate-ui exit success, the bless seen).
fn run_gate_ui(parent: &Path, extra_env: &[(&str, &Path)]) -> (bool, String, String) {
    let tree = parent.join("tree");
    let t = parent.parent().unwrap();
    std::fs::create_dir_all(tree.join("scripts")).unwrap();
    for s in [
        "scripts/gate-ui",
        "scripts/libtest-guard",
        "rust-toolchain.toml",
    ] {
        std::fs::copy(root().join(s), tree.join(s)).unwrap();
    }
    write_exe(
        &tree.join("scripts/ui-build"),
        "#!/usr/bin/env bash\nexit 0\n",
    );
    write(
        &tree.join("Cargo.toml"),
        b"[workspace]\nmembers = [\"crates/wardenlens-e2e\"]\nresolver = \"2\"\n",
    );
    write(
        &tree.join("crates/wardenlens-e2e/Cargo.toml"),
        b"[package]\nname = \"wardenlens-e2e\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(&tree.join("crates/wardenlens-e2e/src/lib.rs"), b"");
    write(
        &tree.join("crates/wardenlens-e2e/tests/t.rs"),
        b"#[test]\n#[ignore]\nfn records_bless() {\n    let v = std::env::var(\"WARDENLENS_BLESS\").unwrap_or_else(|_| \"unset\".into());\n    std::fs::write(std::env::var(\"FAKE_LOG\").unwrap(), &v).unwrap();\n    // Like the real baseline writer WITHOUT the gate-marker refusal (layer a): a bless rewrites a baseline.\n    if v == \"1\" {\n        let p = std::path::Path::new(env!(\"CARGO_MANIFEST_DIR\")).join(\"baselines/x.png\");\n        std::fs::write(p, \"blessed\").unwrap();\n    }\n}\n",
    );
    write(
        &tree.join("crates/wardenlens-e2e/baselines/x.png"),
        b"committed",
    );
    write(
        &tree.join("crates/wardenlens-e2e/expected-tests.txt"),
        b"1\n",
    );
    let (cargo, rustc) = real_cargo_and_rustc();
    let target = t.join("target");
    // The lock file for --locked (no dependencies: offline is enough).
    let lock = Command::new(&cargo)
        .arg("generate-lockfile")
        .current_dir(&tree)
        .env("RUSTC", &rustc)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    assert!(lock.status.success(), "{lock:?}");
    write(&t.join("libdir/libstd-0123456789abcdef.rlib"), b"");
    write_exe(
        &t.join("bin/rustc"),
        "#!/usr/bin/env bash\necho \"$FAKE_LIBDIR\"\n",
    );
    write_exe(
        &t.join("bin/cargo"),
        "#!/usr/bin/env bash\nif [[ $* == *wardenlens-e2e* ]]; then RUSTC=\"$REAL_RUSTC\" exec \"$REAL_CARGO\" \"$@\"; fi\nexit 0\n",
    );
    let log = t.join("log");
    let path = format!(
        "{}:{}",
        t.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = Command::new(tree.join("scripts/gate-ui"));
    cmd.current_dir(&tree)
        .env("PATH", path)
        .env("FAKE_LOG", &log)
        .env("FAKE_LIBDIR", t.join("libdir"))
        .env("REAL_CARGO", &cargo)
        .env("REAL_RUSTC", &rustc)
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("WARDENLENS_BLESS")
        .env_remove("WARDENLENS_WRITE_PNG_FIXTURE");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let detail = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (
        out.status.success(),
        std::fs::read_to_string(log).unwrap_or_default(),
        detail,
    )
}

/// ADR 0011 section 9 (#473 r2): gate-ui refuses a caller's `WARDENLENS_BLESS` because a bless turns every screenshot
/// mismatch into a rewrite that passes. Cargo's `[env]` table puts the same variable into the test process without it
/// ever being in gate-ui's environment: from a `.cargo/config.toml` in any parent directory of the tree, or in
/// `$CARGO_HOME`. The gate must not pass a run in which the e2e tests saw `WARDENLENS_BLESS=1`.
#[test]
fn a_cargo_config_env_bless_does_not_reach_a_passing_gate_e2e_run() {
    // Control: no config, the toy test sees no bless and the step passes.
    {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        let (ok, seen, detail) = run_gate_ui(&parent, &[]);
        assert!(ok, "control run failed: {detail}");
        assert_eq!(seen, "unset", "{detail}");
    }
    let config = b"[env]\nWARDENLENS_BLESS = \"1\"\n";
    let mut weakened = Vec::new();
    // (a) A parent directory's cargo config (a worktree under a checkout, a home-level project directory).
    {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        write(&parent.join(".cargo/config.toml"), config);
        let (ok, seen, detail) = run_gate_ui(&parent, &[]);
        if ok && seen == "1" {
            weakened.push(format!("parent .cargo/config.toml: {detail}"));
        }
    }
    // (b) The caller's CARGO_HOME config (an environment variable gate-ui does not refuse).
    {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        let home = tmp.path().join("cargo-home");
        write(&home.join("config.toml"), config);
        let (ok, seen, detail) = run_gate_ui(&parent, &[("CARGO_HOME", &home)]);
        if ok && seen == "1" {
            weakened.push(format!("CARGO_HOME config.toml: {detail}"));
        }
    }
    assert!(
        weakened.is_empty(),
        "gate-ui passed while the e2e tests ran with WARDENLENS_BLESS=1 ({} channel(s)): {weakened:#?}",
        weakened.len()
    );
}

/// generate.sh "refuses the committed fixtures directory" and "never replaces a committed file". It locates the fixtures
/// directory from `BASH_SOURCE`, so run through a symlink to the script (a maintainer's `~/bin` link) it compares the
/// output directory with the LINK's directory and renames the new encodes over the committed fixtures.
#[test]
fn generate_through_a_symlinked_script_still_refuses_the_fixtures_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let fixtures = t.join("fixtures");
    std::fs::create_dir_all(&fixtures).unwrap();
    std::fs::copy(
        root().join("crates/wardenlens-e2e/fixtures/generate.sh"),
        fixtures.join("generate.sh"),
    )
    .unwrap();
    let committed = fixtures.join("testpattern-320x180.mp4");
    write(&committed, b"COMMITTED");
    write_exe(
        &t.join("bin/ffmpeg"),
        "#!/usr/bin/env bash\nfor a; do last=$a; done\nprintf 'NEW ENCODE' >\"$last\"\n",
    );
    std::fs::create_dir_all(t.join("links")).unwrap();
    std::os::unix::fs::symlink(fixtures.join("generate.sh"), t.join("links/gen")).unwrap();
    let path = format!(
        "{}:{}",
        t.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("bash")
        .arg(t.join("links/gen"))
        .arg(&fixtures)
        .env("PATH", path)
        .output()
        .unwrap();
    assert_eq!(
        std::fs::read(&committed).unwrap(),
        b"COMMITTED",
        "the committed fixture was replaced through a symlinked generate.sh: {out:?}"
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}
