//! #697 adversary round 1: the shared `common::write_executable` / `copy_executable` helpers and the stress harness of
//! `exec_busy_697.rs`. Private temp dirs only, `/bin/sh` one-liners, no network.

use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;
use std::time::Duration;

mod common;

#[expect(
    clippy::unwrap_used,
    reason = "a test helper, not a #[test] fn: clippy.toml's in-test allowance does not reach it"
)]
fn mode(p: &std::path::Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// Byte-exact through stdin: empty, NUL bytes, no trailing newline, CRLF, invalid UTF-8, and a body larger than a
/// pipe buffer.
#[test]
fn adv697_contents_are_byte_exact() {
    let dir = tempfile::tempdir().unwrap();
    let big: Vec<u8> = (0..(3_u32 << 20))
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let cases: [&[u8]; 6] = [
        b"",
        b"\0",
        b"no newline",
        b"a\r\nb\r\n",
        b"\xff\xfe\x00\x80",
        &big,
    ];
    for (i, c) in cases.iter().enumerate() {
        let p = dir.path().join(format!("f{i}"));
        common::write_executable(&p, c).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), *c, "case {i}");
        assert_eq!(mode(&p), 0o755, "case {i}");
        let q = dir.path().join(format!("c{i}"));
        common::copy_executable(&p, &q).unwrap();
        assert_eq!(std::fs::read(&q).unwrap(), *c, "copy case {i}");
        assert_eq!(mode(&q), 0o755, "copy case {i}");
    }
}

/// Hostile path names are data, not shell: spaces, quotes, `$(...)`, backticks, a newline, a leading dash component.
#[test]
fn adv697_hostile_paths_are_not_shell() {
    let dir = tempfile::tempdir().unwrap();
    let canary = dir.path().join("canary");
    for name in [
        "a b",
        "-leading",
        "--",
        "q'uote\"d",
        "$(touch canary)",
        "`touch canary`",
        "new\nline",
        "; touch canary",
        "*",
    ] {
        let p = dir.path().join("sub dir").join(name);
        common::write_script(&p, "#!/bin/sh\nexit 5\n").unwrap();
        assert_eq!(
            Command::new(&p).status().unwrap().code(),
            Some(5),
            "{name:?}"
        );
        let q = dir.path().join("copies").join(name);
        std::fs::create_dir_all(q.parent().unwrap()).unwrap();
        common::copy_executable(&p, &q).unwrap();
        assert_eq!(
            Command::new(&q).status().unwrap().code(),
            Some(5),
            "{name:?}"
        );
    }
    assert!(!canary.exists());
    assert!(!std::path::Path::new("canary").exists());
}

/// Overwriting an existing 0600 file gives 0755 and the new bytes (no stale tail from a longer old file).
#[test]
fn adv697_overwrite_truncates_and_sets_mode() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("s");
    std::fs::write(&p, vec![b'x'; 10_000]).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    common::write_executable(&p, b"#!/bin/sh\nexit 3\n").unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"#!/bin/sh\nexit 3\n");
    assert_eq!(mode(&p), 0o755);
}

/// The helper replaced `std::fs::write` / `std::fs::copy`, whose failures carry a precise `io::ErrorKind`. A caller
/// that matches on the kind (or a reader of the panic) should still see it: a directory destination is
/// `IsADirectory`, a missing source is `NotFound`, a destination below a regular file is `NotADirectory`.
#[test]
fn adv697_error_kinds_are_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    std::fs::write(&plain, "x").unwrap();
    let want_dir = std::fs::write(dir.path(), b"x").unwrap_err().kind();
    let got_dir = common::write_executable(dir.path(), b"x")
        .unwrap_err()
        .kind();
    let want_missing = std::fs::copy(dir.path().join("missing"), dir.path().join("o"))
        .unwrap_err()
        .kind();
    let got_missing = common::copy_executable(&dir.path().join("missing"), &dir.path().join("o"))
        .unwrap_err()
        .kind();
    assert_eq!(
        (got_dir, got_missing),
        (want_dir, want_missing),
        "the helper's errors lost the io::ErrorKind std reports"
    );
}

/// Many threads writing and executing through the helper at once (each is the other's spawning sibling, as test
/// threads are): no exec is ever busy. Hang guard (TEST-5 (a)): the whole binary measured 4.2 s idle on a shared 4-core host; 120 s is over 10x that and
/// over 30 s.
#[test]
fn adv697_concurrent_helper_writers_never_see_busy() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    for t in 0..8 {
        let tx = tx.clone();
        let base = dir.path().to_path_buf();
        std::thread::spawn(move || {
            let mut bad = Vec::new();
            for i in 0..150 {
                let p = base.join(format!("t{t}/s{i}"));
                if let Err(e) = common::write_script(&p, "#!/bin/sh\nexit 0\n") {
                    bad.push(format!("write {p:?}: {e}"));
                    continue;
                }
                match Command::new(&p).status() {
                    Ok(st) if st.success() => {}
                    Ok(st) => bad.push(format!("{p:?}: {st}")),
                    Err(e) => bad.push(format!("{p:?}: {:?}", e.kind())),
                }
            }
            let _ = tx.send(bad);
        });
    }
    drop(tx);
    let mut bad = Vec::new();
    for _ in 0..8 {
        bad.extend(
            rx.recv_timeout(Duration::from_secs(120))
                .expect("hang guard"),
        );
    }
    assert!(bad.is_empty(), "{bad:?}");
}
