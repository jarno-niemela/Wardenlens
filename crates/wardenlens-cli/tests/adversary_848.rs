//! Adversarial tests for #848: `wardenlens camera motion` through the real binary. Several processes
//! that change at once, a running `serve`, odd arguments and output that cannot be written.
//! Synthetic temporary sites only; the environment is cleared.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::num::NonZeroU16;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use wardenlens_core::camera::{CameraId, ModelRef, RtspPath, StreamSet};
use wardenlens_core::entry::EntryKind;
use wardenlens_core::motion::{MotionSettings, Setting as _};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{CameraRecord, Index, StoredMotionSettings};
use wardenlens_vault::{Scan, Value};

struct Site {
    dir: tempfile::TempDir,
}

impl Site {
    fn new(ids: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in [".", "state", "keys", "hot", "archive"] {
            let p = dir.path().join(d);
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = port.local_addr().unwrap().port();
        let t = dir.path().display();
        let config = format!(
            "[api]\nlisten = \"127.0.0.1:{port}\"\n[storage]\nhot_root = \"{t}/hot\"\n\
             archive_root = \"{t}/archive\"\n[database]\npath = \"{t}/state/index.db\"\n\
             [secrets]\nkey_file = \"{t}/keys/secrets.key\"\n"
        );
        let site = Self { dir };
        let path = site.dir.path().join("wardenlens.toml");
        fs::write(&path, config).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut index = Index::open(&site.db()).unwrap();
        for id in ids {
            let record = CameraRecord::new(
                CameraId::new(id).unwrap(),
                ModelRef::new("acme", "none").unwrap(),
                NonZeroU16::MIN,
                StreamSet::new(RtspPath::new("/main").unwrap(), None),
            );
            let at = UnixMs::new(1_700_000_000_000).unwrap();
            index.insert_camera(&record, &[], at).unwrap();
        }
        site
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("state/index.db")
    }

    fn command<S: AsRef<OsStr>>(&self, args: &[S]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_wardenlens"));
        c.env_clear().arg("--config");
        c.arg(self.dir.path().join("wardenlens.toml"));
        c.args(args).stdin(Stdio::null());
        c
    }

    /// Exit code, stdout, stderr.
    fn run<S: AsRef<OsStr>>(&self, args: &[S]) -> (Option<i32>, String, String) {
        let out = self.command(args).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8_lossy(&b).into_owned();
        (out.status.code(), text(out.stdout), text(out.stderr))
    }

    fn stored(&self, id: &str) -> StoredMotionSettings {
        let index = Index::open(&self.db()).unwrap();
        let stored = index.motion_settings(&CameraId::new(id).unwrap());
        stored.unwrap().unwrap()
    }
}

/// The value of `"key":"..."` in a JSON log line.
fn field(line: &str, key: &str) -> String {
    let (_, rest) = line.split_once(&format!("\"{key}\":\"")).unwrap();
    rest.split('"').next().unwrap().to_owned()
}

/// Each process logs what it replaced. Together the lines must be one path from the default to what
/// is stored: every value is left as often as it is entered, but for the first and the last one.
#[test]
fn processes_that_change_at_once_log_one_unbroken_history() {
    let site = Site::new(&["cam-a", "cam-b"]);
    let methods = ["difference", "mixture", "census", "flow", "average"];
    let logs: Vec<String> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..4_usize)
            .map(|w| {
                let site = &site;
                s.spawn(move || {
                    let mut all = String::new();
                    for i in 0..5 {
                        let method = methods[(w + i * (w + 1)) % 5];
                        let detect = ["on", "off", "auto"][(w + i) % 3];
                        let (code, _, err) = site.run(&[
                            "--log-format",
                            "json",
                            "camera",
                            "motion",
                            "cam-a",
                            "--method",
                            method,
                            "--detect",
                            detect,
                        ]);
                        assert_eq!(code, Some(0), "{err}");
                        all.push_str(&err);
                    }
                    all
                })
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    let end = site.stored("cam-a").settings.named();
    let begin = MotionSettings::default().named();
    let lines: Vec<&str> = logs.iter().flat_map(|l| l.lines()).collect();
    let lines: Vec<&str> = lines
        .into_iter()
        .filter(|l| l.contains("was changed"))
        .collect();
    assert!(lines.len() > 5, "{lines:?}");
    for ((name, first), (_, last)) in begin.into_iter().zip(end) {
        let mut balance = BTreeMap::from([(first.to_owned(), 0_i32)]);
        for l in lines.iter().filter(|l| field(l, "setting") == name) {
            assert_ne!(field(l, "old"), field(l, "new"));
            *balance.entry(field(l, "old")).or_default() -= 1;
            *balance.entry(field(l, "new")).or_default() += 1;
        }
        *balance.entry(first.to_owned()).or_default() += 1;
        *balance.entry(last.to_owned()).or_default() -= 1;
        assert!(balance.values().all(|n| *n == 0), "{name}: {balance:?}");
    }
    assert_eq!(site.stored("cam-b").settings, MotionSettings::default());
}

#[test]
fn odd_arguments_are_refused_without_a_change_or_an_echo() {
    let site = Site::new(&["cam-a"]);
    let id = |id: &str| {
        vec![
            id.as_bytes().to_vec(),
            b"--detect".to_vec(),
            b"off".to_vec(),
        ]
    };
    let with = |v: &[u8]| vec![b"cam-a".to_vec(), b"--detect".to_vec(), v.to_vec()];
    let mut rows = vec![
        id(""),
        id("CAM-A"),
        id("cam-a "),
        id("cam-a\n"),
        id("cam\u{2010}a"),
        id("../cam-a"),
        id("cam-a' OR '1'='1"),
        id("%"),
        id("*"),
        id(&"c".repeat(33)),
        id(&"c".repeat(100_000)),
        id("cam-b"),
        with(b"off\n"),
        with(b"\xff\xfe"),
        with(b"off\0".strip_suffix(b"\0").unwrap().repeat(2).as_slice()),
        with("\u{ff4f}ff".as_bytes()),
        with(b"o\x1b[31mff"),
        with(b"sentinel".repeat(10_000).as_slice()),
        with(b"--detect"),
        vec![
            b"cam-a".to_vec(),
            b"cam-a".to_vec(),
            b"--detect=off".to_vec(),
        ],
        vec![b"--detect=off".to_vec()],
        vec![b"cam-a".to_vec(), b"--detect".to_vec()],
        vec![b"cam-a".to_vec(), b"--detect=".to_vec()],
        vec![
            b"cam-a".to_vec(),
            b"--detect=off".to_vec(),
            b"--detect=on".to_vec(),
        ],
        vec![
            b"cam-a".to_vec(),
            b"--detect=off".to_vec(),
            b"--device=GPU".to_vec(),
        ],
    ];
    rows.push(vec![b"cam-a\xff".to_vec(), b"--detect=off".to_vec()]);
    for row in rows {
        let mut args = vec![OsStr::new("camera"), OsStr::new("motion")];
        args.extend(row.iter().map(|a| OsStr::from_bytes(a)));
        let (code, out, err) = site.run(&args);
        let shown: Vec<_> = args
            .iter()
            .map(|a| a.to_string_lossy().chars().take(40).collect::<String>())
            .collect();
        assert!(matches!(code, Some(1 | 2)), "{shown:?}: {code:?} {err}");
        assert_eq!(out, "", "{shown:?}");
        assert!(
            !err.contains("sentinel") && !err.contains('\u{1b}'),
            "{shown:?}: {err}"
        );
        assert!(
            !err.contains("panicked") && !err.contains("was changed"),
            "{shown:?}: {err}"
        );
        assert!(err.len() < 2000, "{shown:?}");
        assert_eq!(
            site.stored("cam-a").settings,
            MotionSettings::default(),
            "{shown:?}"
        );
    }
}

/// Output that cannot be written is an error of its own, never a panic, and the change is whole.
#[test]
fn output_that_cannot_be_written_does_not_panic() {
    for full in ["stdout", "stderr", "both"] {
        let site = Site::new(&["cam-a"]);
        let sink = || {
            Stdio::from(
                fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/full")
                    .unwrap(),
            )
        };
        let mut c = site.command(&["camera", "motion", "cam-a", "--detect", "off"]);
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        if full != "stderr" {
            c.stdout(sink());
        }
        if full != "stdout" {
            c.stderr(sink());
        }
        let out = c.output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_ne!(out.status.code(), Some(101), "{full}: {err}");
        assert!(out.status.code().is_some(), "{full}: a signal");
        assert_eq!(
            site.stored("cam-a").settings.detect.as_str(),
            "off",
            "{full}"
        );
    }
}

/// `serve` has the index open while the command changes it, and starts again with an unknown value.
#[test]
fn a_running_service_neither_blocks_a_change_nor_dies_of_an_unknown_value() {
    let site = Site::new(&["cam-a", "cam-b"]);
    let (code, _, err) = site.run(&["secrets", "init"]);
    assert_eq!(code, Some(0), "{err}");
    let key = wardenlens_secrets::KeyFile::load(&site.dir.path().join("keys/secrets.key")).unwrap();
    drop(wardenlens_vault::Vault::create(&site.dir.path().join("state/vault.db"), key).unwrap());
    let mut seen = Vec::new();
    for round in 0..2 {
        if round == 1 {
            let c = break_the_method(&site);
            assert!(c, "the value was not written");
            assert_eq!(site.stored("cam-a").unknown, ["motion_method"]);
        }
        let mut child = site
            .command(&["serve"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let pipe = child.stderr.take().unwrap();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let mut log = Vec::new();
        // A hang guard, not an order of events.
        while let Ok(line) = rx.recv_timeout(Duration::from_secs(60)) {
            let is_up = line.contains("listening");
            log.push(line);
            if is_up {
                break;
            }
        }
        let args = [
            "camera",
            "motion",
            "cam-a",
            "--sensitivity",
            ["high", "low"][round],
        ];
        let changed = site.run(&args);
        let alive = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        reader.join().unwrap();
        assert!(alive, "{log:#?}");
        assert!(log.last().unwrap().contains("listening"), "{log:#?}");
        assert_eq!(changed.0, Some(0), "{changed:?}");
        assert!(changed.2.contains("motion_sensitivity"), "{changed:?}");
        seen.push(log.iter().filter(|l| l.contains("cam-b")).count());
    }
    let end = site.stored("cam-a");
    assert_eq!(end.unknown, [""; 0]);
    assert_eq!(end.settings.sensitivity.as_str(), "low");
    assert!(seen[0] > 0);
    assert_eq!(seen[0], seen[1], "cam-b is treated as before");
}

/// Changes one letter of the stored method of `cam-a`, which no CHECK sees.
fn break_the_method(site: &Site) -> bool {
    drop(Index::open(&site.db()).unwrap());
    let mut bytes = fs::read(site.db()).unwrap();
    let row = b"autoaveragehighauto";
    let at: Vec<usize> = (0..bytes.len())
        .filter(|i| bytes[*i..].starts_with(row))
        .collect();
    if at.len() != 1 {
        return false;
    }
    bytes[at[0] + 4] = b'A';
    fs::write(site.db(), bytes).unwrap();
    true
}

/// ADR 0019 section 6: a listed channel without a password is a fault, and "stays off with that
/// cause". The service gets no events from such a camera, so the display must not say that it does.
#[test]
fn a_camera_without_a_password_is_not_shown_as_reporting_motion_itself() {
    let site = Site::new(&[]);
    let (code, _, err) = site.run(&["secrets", "init"]);
    assert_eq!(code, Some(0), "{err}");
    let key = wardenlens_secrets::KeyFile::load(&site.dir.path().join("keys/secrets.key")).unwrap();
    let mut vault =
        wardenlens_vault::Vault::create(&site.dir.path().join("state/vault.db"), key).unwrap();
    // As an import of a camera without a login leaves it: it is recorded.
    let id = CameraId::new("cam-a").unwrap();
    for (kind, text) in [
        (EntryKind::Host, "192.0.2.50"),
        (EntryKind::DisplayName, "Synthetic yard"),
    ] {
        let value = Value::Text(text.to_owned().into());
        let entry = id.entry_id(kind).unwrap();
        vault.set(&entry, kind, &value, Scan::Normal).unwrap();
    }
    drop(vault);
    let record = CameraRecord::new(
        CameraId::new("cam-a").unwrap(),
        ModelRef::new("reolink", "rlc-520a").unwrap(),
        NonZeroU16::MIN,
        StreamSet::new(RtspPath::new("/main").unwrap(), None),
    );
    let at = UnixMs::new(1_700_000_000_000).unwrap();
    let mut index = Index::open(&site.db()).unwrap();
    index.insert_camera(&record, &[], at).unwrap();
    drop(index);
    let (code, out, err) = site.run(&["camera", "motion", "cam-a"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        !out.contains("(off for this camera: it reports motion itself)"),
        "{out}{err}"
    );
}
