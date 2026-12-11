//! Adversary round 3 for #473: cargo `[env]` entries with `force = true` against gate-ui's e2e run (the marker of layer
//! (a) and the bundle the run tests), and generate.sh's self-location through a hard link. No Chrome, no ffmpeg: a toy
//! `wardenlens-e2e` run by the REAL cargo behind the repository's own gate-ui and libtest-guard (copied).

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
        b"#[test]\n#[ignore]\nfn records_env() {\n    let g = match std::env::var_os(\"WARDENLENS_E2E_GATE\") { Some(v) => format!(\"present:{}\", v.to_string_lossy()), None => \"absent\".into() };\n    let d = std::env::var(\"WARDENLENS_UI_DIST\").unwrap_or_else(|_| \"unset\".into());\n    std::fs::write(std::env::var(\"FAKE_LOG\").unwrap(), format!(\"{g}\\n{d}\")).unwrap();\n}\n",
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

/// Layer (a) claims cargo's `[env]` cannot make the marker absent. A `force = true` entry overrides it to the empty
/// string: the test process must still see it PRESENT (that is what `bless_requested` tests).
#[test]
fn a_forced_empty_cargo_env_entry_leaves_the_gate_marker_present() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("parent");
    write(
        &parent.join(".cargo/config.toml"),
        b"[env]\nWARDENLENS_E2E_GATE = { value = \"\", force = true }\n",
    );
    let (ok, seen, detail) = run_gate_ui(&parent, &[]);
    assert!(ok, "{detail}");
    assert!(
        seen.starts_with("present:"),
        "the marker was absent in the test process: {seen:?} {detail}"
    );
}

/// gate-ui step 5 builds the bundle and exports `WARDENLENS_UI_DIST="$PWD/target/ui/dist"` so the e2e tests run against
/// the UI of THIS tree (ADR 0011 section 9's audit: "`WARDENLENS_UI_DIST` is set below"). The same cargo `[env]` channel
/// that round 2 used for `WARDENLENS_BLESS`, with `force = true`, points the run at any other bundle (an old build whose
/// screenshots still match the baselines), and the gate passes for a UI it never tested.
#[test]
fn a_forced_cargo_env_entry_cannot_point_the_gate_e2e_run_at_another_ui_bundle() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("parent");
    write(
        &parent.join(".cargo/config.toml"),
        b"[env]\nWARDENLENS_UI_DIST = { value = \"/stale/dist\", force = true }\n",
    );
    let (ok, seen, detail) = run_gate_ui(&parent, &[]);
    let dist = seen.lines().nth(1).unwrap_or_default().to_owned();
    assert!(
        !ok || dist.ends_with("/tree/target/ui/dist"),
        "gate-ui passed while the e2e tests ran against WARDENLENS_UI_DIST={dist:?}, not the bundle it built: {detail}"
    );
}

/// generate.sh "refuses the committed fixtures directory" by comparing with the script's own directory. A HARD link to
/// the script (a maintainer's `~/bin/gen`, made with `ln` and not `ln -s`) resolves to the link's own directory, so the
/// committed fixtures directory passes the check and the new encodes are renamed over the committed files.
#[test]
fn generate_through_a_hard_linked_script_still_refuses_the_fixtures_directory() {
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
    std::fs::hard_link(fixtures.join("generate.sh"), t.join("links/gen")).unwrap();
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
        "the committed fixture was replaced through a hard-linked generate.sh: {out:?}"
    );
}
