//! #67: `wardenlens camera ...` through the real binary. The paths that need a camera are tested
//! in `commands::camera::tests` against a loopback fake; here are the checks that must hold for
//! the process as a user runs it: no password on argv, refusal of this machine's own addresses
//! and the metadata address before any connection, and no side effects of the read-only commands.
//!
//! Nothing here sends multicast or reads `~/.config`: the environment is cleared, every path is
//! under a temporary directory and `discover` is only run with an argument it refuses.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml in-tests allowances do not reach them"
)]

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

struct Site {
    dir: TempDir,
}

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in [".", "state", "keys"] {
            let p = dir.path().join(d);
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let t = dir.path().display();
        let config = format!(
            "[api]\nlisten = \"127.0.0.1:8080\"\n[storage]\nhot_root = \"{t}/hot\"\n\
             archive_root = \"{t}/archive\"\n[database]\npath = \"{t}/state/index.db\"\n\
             [secrets]\nkey_file = \"{t}/keys/secrets.key\"\n"
        );
        let site = Self { dir };
        fs::write(site.config(), config).unwrap();
        fs::set_permissions(site.config(), fs::Permissions::from_mode(0o600)).unwrap();
        site
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("wardenlens.toml")
    }

    fn state_files(&self) -> Vec<String> {
        fs::read_dir(self.dir.path().join("state"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_wardenlens"))
            .env_clear()
            .arg("--config")
            .arg(self.config())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The child may exit before it reads: a broken pipe here is not a failure.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        child.wait_with_output().unwrap()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

const ADD: [&str; 10] = [
    "camera",
    "add",
    "--id",
    "cam-a",
    "--model",
    "reolink/rlc-520a",
    "--username",
    "synthetic-user",
    "--host",
    "HOST",
];

fn add_for(host: &str, extra: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = ADD.iter().map(|s| (*s).to_owned()).collect();
    if let Some(last) = v.last_mut() {
        host.clone_into(last);
    }
    v.extend(extra.iter().map(|s| (*s).to_owned()));
    v
}

fn run_add(site: &Site, host: &str, extra: &[&str], stdin: &str) -> Output {
    let args = add_for(host, extra);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    site.run(&refs, stdin)
}

#[test]
fn a_password_on_the_command_line_is_a_usage_error_that_does_not_echo_it() {
    let site = Site::new();
    let out = run_add(
        &site,
        "192.0.2.10",
        &["--password", "hunter2-sentinel"],
        "x\n",
    );
    assert_eq!(out.status.code(), Some(2));
    let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
    assert!(!all.contains("hunter2-sentinel"), "{all}");
    assert_eq!(site.state_files().len(), 0);
}

/// This machine's own addresses and the metadata address are refused with exit 1 before a
/// connection is made and before the password is read; nothing is created.
#[test]
fn own_and_metadata_addresses_are_refused_by_the_binary() {
    let site = Site::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    for host in [
        "127.0.0.1",
        "127.0.0.2",
        "::1",
        "0.0.0.0",
        "169.254.169.254",
    ] {
        let out = run_add(&site, host, &["--onvif-port", &port], "synthetic-pw\n");
        assert_eq!(out.status.code(), Some(1), "{host}: {}", text(&out.stderr));
        let err = text(&out.stderr);
        assert!(err.contains("host refused"), "{host}: {err}");
        assert!(!err.contains("synthetic-pw"));
    }
    assert!(
        listener.accept().is_err(),
        "the refused host was connected to"
    );
    assert_eq!(site.state_files().len(), 0);
}

#[test]
fn list_and_remove_on_an_empty_site_change_nothing() {
    let site = Site::new();
    let out = site.run(&["camera", "list"], "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "no cameras are registered\n");
    let out = site.run(&["camera", "remove", "nobody"], "");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("no camera with that id"));
    assert_eq!(site.state_files().len(), 0);
}

/// `discover` refuses a timeout it cannot use without sending anything.
#[test]
fn discover_refuses_a_zero_timeout_before_probing() {
    let site = Site::new();
    for t in ["0", "0s", "abc", "-1s"] {
        let out = site.run(&["camera", "discover", "--timeout", t], "");
        assert_eq!(out.status.code(), Some(2), "{t}");
    }
}

/// #848: `main` hides what clap says about values, so the command itself has to list the valid ones.
#[test]
fn camera_motion_lists_the_valid_values_and_logs_a_change_to_stderr() {
    use wardenlens_core::camera::{CameraId, ModelRef, RtspPath, StreamSet};
    let site = Site::new();
    let record = wardenlens_index::CameraRecord::new(
        CameraId::new("cam-a").unwrap(),
        ModelRef::new("acme", "none").unwrap(),
        std::num::NonZeroU16::MIN,
        StreamSet::new(RtspPath::new("/main").unwrap(), None),
    );
    let at = wardenlens_core::time::UnixMs::new(1_700_000_000_000).unwrap();
    let mut index = wardenlens_index::Index::open(&site.dir.path().join("state/index.db")).unwrap();
    index.insert_camera(&record, &[], at).unwrap();
    drop(index);

    let out = site.run(&["camera", "motion", "cam-a", "--method", "sentinel"], "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "error: unknown value for `--method`; the valid ones are: difference, average, mixture, census, flow\n"
    );

    let out = site.run(
        &[
            "--log-format",
            "json",
            "camera",
            "motion",
            "cam-a",
            "--detect",
            "off",
        ],
        "",
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stdout).contains("detect       off\n"));
    let err = text(&out.stderr);
    let lines: Vec<&str> = err.lines().filter(|l| l.contains("was changed")).collect();
    assert_eq!(lines.len(), 1, "{err}");
    for part in [
        r#""by":"cli""#,
        r#""camera":"cam-a""#,
        r#""old":"auto""#,
        r#""new":"off""#,
    ] {
        assert!(lines[0].contains(part), "{part}: {err}");
    }
}
