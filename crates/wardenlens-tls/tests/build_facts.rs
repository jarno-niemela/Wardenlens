//! Build facts of ADR 0016 (#497), checked against the repository's own dependency graph with `cargo tree` and cargo's JSON
//! build messages: no `ring` feature for rustls, tokio-rustls or rcgen (Decision 1, obligation 7); the `testing` feature
//! of this crate absent from the CLI's normal build (Downstream item 1); and the vendored AWS-LC build (section 7,
//! obligation 8). Each check is a function over text, so the fixtures at the end prove it can fail.
//!
//! The `.cargo/config.toml`, Dockerfile and `deny.toml` pins are checked statically by `scripts/tests/tls-build-pins.test.sh`.
//! These live checks run cargo offline (`--locked --offline`), in the repository, so `.cargo/config.toml` applies.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Run cargo in the repository (no shell) with extra environment variables; return stdout, or the failure.
fn cargo(args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let program = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(program)
        .args(args)
        .envs(env.iter().copied())
        .current_dir(repo_root())
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "cargo {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

// ---- the checks, over text ----

/// `cargo tree -e features -i <crate>`: no `<crate> feature "ring"` or `"default"` line, and the tree exists. `default`
/// is refused too: rcgen's default set contains ring, and tokio-rustls's contains `aws_lc_rs` and logging, so each is
/// declared with `default-features = false`.
fn ring_or_default_feature(krate: &str, tree: &str) -> Vec<String> {
    let mut found = Vec::new();
    for feature in ["ring", "default"] {
        let needle = format!("{krate} feature \"{feature}\"");
        if tree.lines().any(|l| {
            l.contains(&needle)
                && !l.contains(&format!("-{needle}"))
                && !l.contains(&format!("_{needle}"))
        }) {
            found.push(format!("{krate} has the `{feature}` feature enabled"));
        }
    }
    if !tree.lines().any(|l| l.starts_with(&format!("{krate} v"))) {
        found.push(format!("{krate} is not in the feature tree"));
    }
    found
}

/// `cargo tree -e normal,build,dev -i ring`: ring is the HMAC of `wardenlens-api` only; no TLS crate reaches it.
/// The A2 follow-up (ADR 0016: move that HMAC to `aws_lc_rs::hmac` and drop `ring`) removes `ring` from the graph, so
/// this check then fails on "ring is not in the reverse tree" by design: the A2 change deletes this check with it.
fn ring_reachable_from(tree: &str) -> Vec<String> {
    let mut found = Vec::new();
    for krate in ["rustls", "rustls-webpki", "tokio-rustls", "rcgen"] {
        if tree.lines().any(|l| {
            l.trim_start_matches(['│', '├', '└', '─', ' '])
                .starts_with(&format!("{krate} v"))
        }) {
            found.push(format!("ring is reachable from {krate}"));
        }
    }
    if !tree.lines().any(|l| l.starts_with("ring v")) {
        found.push("ring is not in the reverse tree (it is the HMAC of wardenlens-api)".to_owned());
    }
    found
}

/// `cargo tree --workspace -e normal,build,features -i wardenlens-tls`: the reverse tree of the TLS crate over every
/// workspace crate's normal and build edges (dev-dependencies are not in it). No `testing` feature edge may appear:
/// it is for dev-dependency use only, so a crate that enables it in `[dependencies]` ships the helpers.
fn testing_outside_dev(tree: &str) -> Vec<String> {
    let mut found = Vec::new();
    if tree.contains("wardenlens-tls feature \"testing\"") {
        found.push("wardenlens-tls/testing is enabled outside dev-dependencies".to_owned());
    }
    if !tree.lines().any(|l| l.starts_with("wardenlens-tls v")) {
        found.push("the wardenlens-tls tree is missing".to_owned());
    }
    found
}

/// The values of a flat JSON string array `"key":["a","b"]` in one cargo message line.
fn json_array(line: &str, key: &str) -> Vec<String> {
    let Some((_, rest)) = line.split_once(&format!("\"{key}\":[")) else {
        return Vec::new();
    };
    let body = rest.split(']').next().unwrap_or_default();
    body.split(',')
        .map(|v| v.trim().trim_matches('"').to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

fn json_string(line: &str, key: &str) -> String {
    let Some((_, rest)) = line.split_once(&format!("\"{key}\":\"")) else {
        return String::new();
    };
    rest.split('"').next().unwrap_or_default().to_owned()
}

/// `cargo build --message-format=json` lines: the aws-lc-sys build script reports exactly its own static library, from
/// its own `out_dir`, and the compiled archive is there. A system library would be a `dylib=crypto` or a path elsewhere.
fn not_vendored(messages: &str) -> Vec<String> {
    let Some(line) = messages
        .lines()
        .find(|l| l.contains("\"build-script-executed\"") && l.contains("aws-lc-sys"))
    else {
        return vec!["no build-script-executed message for aws-lc-sys".to_owned()];
    };
    let (libs, paths, out) = (
        json_array(line, "linked_libs"),
        json_array(line, "linked_paths"),
        json_string(line, "out_dir"),
    );
    let mut found = Vec::new();
    let own_library = |l: &String| l.starts_with("static=aws_lc_") && l.ends_with("_crypto");
    if libs.len() != 1 || !libs.iter().all(own_library) {
        found.push(format!(
            "aws-lc-sys links {libs:?}, not exactly its own static aws_lc_*_crypto library"
        ));
    }
    for p in &paths {
        if *p != format!("native={out}") {
            found.push(format!("aws-lc-sys links from {p}, outside its out_dir"));
        }
    }
    let archive_built = std::fs::read_dir(&out).is_ok_and(|d| {
        d.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("libaws_lc_") && name.ends_with("_crypto.a")
        })
    });
    if !archive_built {
        found.push(format!("the compiled vendored archive is not in {out:?}"));
    }
    found
}

// ---- live: the repository's own graph ----

#[test]
fn no_ring_feature_is_enabled_for_rustls_tokio_rustls_or_rcgen() {
    for krate in ["rustls", "tokio-rustls", "rcgen"] {
        let tree = cargo(
            &[
                "tree",
                "--locked",
                "--offline",
                "-e",
                "features",
                "--workspace",
                "--all-features",
                "-i",
                krate,
            ],
            &[],
        )
        .unwrap();
        assert_eq!(
            ring_or_default_feature(krate, &tree),
            Vec::<String>::new(),
            "{tree}"
        );
    }
}

#[test]
fn ring_is_not_reachable_from_the_tls_stack() {
    let tree = cargo(
        &[
            "tree",
            "--locked",
            "--offline",
            "-e",
            "normal,build,dev",
            "--workspace",
            "--all-features",
            "-i",
            "ring",
        ],
        &[],
    )
    .unwrap();
    assert_eq!(ring_reachable_from(&tree), Vec::<String>::new(), "{tree}");
}

#[test]
fn the_testing_feature_is_enabled_by_no_workspace_crate_outside_dev_dependencies() {
    let tree = cargo(
        &[
            "tree",
            "--locked",
            "--offline",
            "--workspace",
            "-e",
            "normal,build,features",
            "-i",
            "wardenlens-tls",
        ],
        &[],
    )
    .unwrap();
    assert_eq!(testing_outside_dev(&tree), Vec::<String>::new(), "{tree}");
}

const BUILD: [&str; 7] = [
    "build",
    "-p",
    "wardenlens-tls",
    "--locked",
    "--offline",
    "--message-format=json",
    "--quiet",
];

#[test]
fn aws_lc_sys_is_built_from_its_vendored_source() {
    let messages = cargo(&BUILD, &[]).unwrap();
    assert_eq!(not_vendored(&messages), Vec::<String>::new());
}

#[test]
fn an_environment_asking_for_a_system_aws_lc_does_not_change_the_build() {
    // `.cargo/config.toml` forces both names to 0 for every build in the repository. With both set to 1 in the
    // environment, the build script still sees 0, is not re-run, and reports the same library from the same out_dir.
    let plain = cargo(&BUILD, &[]).unwrap();
    let forced = cargo(
        &BUILD,
        &[
            ("AWS_LC_SYS_USE_SYSTEM", "1"),
            ("AWS_LC_SYS_USE_SYSTEM_x86_64_unknown_linux_gnu", "1"),
        ],
    )
    .unwrap();
    assert_eq!(not_vendored(&forced), Vec::<String>::new());
    let out_dir = |m: &str| {
        json_string(
            m.lines()
                .find(|l| l.contains("build-script-executed") && l.contains("aws-lc-sys"))
                .unwrap(),
            "out_dir",
        )
    };
    assert_eq!(out_dir(&plain), out_dir(&forced));
}

// ---- the fixtures: each check can fail ----

const TREE: &str = "rustls v0.23.48\n├── rustls feature \"aws-lc-rs\"\n│   └── rustls feature \"aws_lc_rs\"\n└── rustls feature \"std\"\n";

#[test]
fn a_ring_or_default_feature_is_flagged_and_an_empty_tree_too() {
    assert_eq!(
        ring_or_default_feature("rustls", TREE),
        Vec::<String>::new()
    );
    for feature in ["ring", "default"] {
        let tree = format!("{TREE}└── rustls feature \"{feature}\"\n");
        assert_eq!(
            ring_or_default_feature("rustls", &tree).len(),
            1,
            "{feature}"
        );
    }
    assert_eq!(ring_or_default_feature("rustls", "").len(), 1);
    // Another crate's feature of the same name is not this crate's.
    assert_eq!(
        ring_or_default_feature(
            "rustls",
            &format!("{TREE}└── tokio-rustls feature \"default\"\n")
        )
        .len(),
        0
    );
}

#[test]
fn ring_reachable_from_a_tls_crate_is_flagged() {
    let ok = "ring v0.17.14\n└── wardenlens-api v0.1.0\n    └── wardenlens-cli v0.1.0\n";
    assert_eq!(ring_reachable_from(ok), Vec::<String>::new());
    for krate in ["rustls", "rustls-webpki", "tokio-rustls", "rcgen"] {
        let tree = format!("{ok}├── {krate} v0.1.0\n");
        assert_eq!(ring_reachable_from(&tree).len(), 1, "{krate}");
    }
    assert_eq!(ring_reachable_from("").len(), 1);
}

#[test]
fn the_testing_feature_outside_dev_dependencies_is_flagged() {
    let ok = "wardenlens-tls v0.1.0\n└── wardenlens-tls feature \"default\"\n";
    assert_eq!(testing_outside_dev(ok), Vec::<String>::new());
    let leaked =
        format!("{ok}└── wardenlens-tls feature \"testing\"\n    └── wardenlens-api v0.1.0\n");
    assert_eq!(testing_outside_dev(&leaked).len(), 1);
    assert_eq!(testing_outside_dev("").len(), 1);
}

fn message(libs: &str, paths: &str, out: &str) -> String {
    format!(
        "{{\"reason\":\"build-script-executed\",\"package_id\":\"registry+https://github.com/rust-lang/crates.io-index#aws-lc-sys@0.47.0\",\"linked_libs\":[{libs}],\"linked_paths\":[{paths}],\"out_dir\":\"{out}\"}}\n"
    )
}

#[test]
fn a_system_or_incomplete_aws_lc_build_is_flagged() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().to_str().unwrap().to_owned();
    std::fs::write(dir.path().join("libaws_lc_0_47_0_crypto.a"), b"").unwrap();
    let good = message(
        "\"static=aws_lc_0_47_0_crypto\"",
        &format!("\"native={out}\""),
        &out,
    );
    assert_eq!(not_vendored(&good), Vec::<String>::new());
    // No message for the crate at all.
    assert_eq!(not_vendored("").len(), 1);
    assert_eq!(not_vendored(&good.replace("aws-lc-sys", "other")).len(), 1);
    // A dynamic system library from a system path.
    let system = message(
        "\"dylib=crypto\"",
        "\"native=/usr/lib/x86_64-linux-gnu\"",
        &out,
    );
    assert_eq!(
        not_vendored(&system).len(),
        2,
        "{:?}",
        not_vendored(&system)
    );
    // The vendored library plus an extra one; the vendored library from a second search path.
    assert_eq!(
        not_vendored(&message(
            "\"static=aws_lc_0_47_0_crypto\",\"dylib=crypto\"",
            &format!("\"native={out}\""),
            &out
        ))
        .len(),
        1
    );
    assert_eq!(
        not_vendored(&message(
            "\"static=aws_lc_0_47_0_crypto\"",
            &format!("\"native={out}\",\"native=/usr/lib\""),
            &out
        ))
        .len(),
        1
    );
    // No library at all.
    assert_eq!(
        not_vendored(&message("", &format!("\"native={out}\""), &out)).len(),
        1
    );
    // The archive is missing from the out_dir.
    let empty = tempfile::tempdir().unwrap();
    let empty_out = empty.path().to_str().unwrap();
    assert_eq!(
        not_vendored(&message(
            "\"static=aws_lc_0_47_0_crypto\"",
            &format!("\"native={empty_out}\""),
            empty_out
        ))
        .len(),
        1
    );
}
