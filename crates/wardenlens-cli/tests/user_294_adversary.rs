//! Adversarial tests for `wardenlens user ...` (#294, round 1): endless input, concurrent adds,
//! trace logging, a stale login rehash after `passwd`, and the terminal state after a signal at
//! the no-echo prompt. Synthetic credentials and a temporary state directory only.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml in-tests allowances do not reach them"
)]

use std::fs;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tempfile::TempDir;
use wardenlens_core::auth_store::ChangeOutcome;
use wardenlens_core::session::{LoginInsert, SessionDigest, SessionLimits, SessionRecord};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserRecord, Username};
use wardenlens_index::Index;

const PW: &str = "synthetic pw one 0001";
const PW2: &str = "synthetic pw two 0002";
/// A generous hang guard, never an ordering device.
const GUARD: Duration = Duration::from_secs(120);

struct Site {
    dir: TempDir,
}

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in [".", "state"] {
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
    fn db(&self) -> PathBuf {
        self.dir.path().join("state/index.db")
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_wardenlens"));
        c.env_clear().arg("--config").arg(self.config()).args(args);
        c
    }
    fn spawn_piped(&self, args: &[&str]) -> Child {
        self.command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
    fn run_with(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut child = self.spawn_piped(args);
        let _ = child.stdin.take().unwrap().write_all(stdin);
        child.wait_with_output().unwrap()
    }
    fn add(&self, name: &str, role: &str, pw: &str) -> Output {
        self.run_with(
            &["user", "add", name, "--role", role],
            format!("{pw}\n").as_bytes(),
        )
    }
    fn users(&self) -> Vec<UserRecord> {
        Index::open(&self.db()).unwrap().list_users().unwrap()
    }
    fn user(&self, name: &str) -> Option<UserRecord> {
        self.users().into_iter().find(|u| u.name.as_str() == name)
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn sign_in(site: &Site, name: &str, tag: u8) -> SessionDigest {
    let user = site.user(name).unwrap();
    let digest = SessionDigest::from_bytes([tag; 32]);
    let now = UnixMs::new(now_ms()).unwrap();
    let login = LoginInsert {
        session: SessionRecord::start(digest.clone(), user.id, now, &SessionLimits::DEFAULT)
            .unwrap(),
        expected_password_changed_at: user.password_changed_at,
        revoke: None,
    };
    Index::open(&site.db())
        .unwrap()
        .insert_session_for_login(&login, now)
        .unwrap();
    digest
}

fn has_session(site: &Site, d: &SessionDigest) -> bool {
    Index::open(&site.db())
        .unwrap()
        .find_session(d)
        .unwrap()
        .is_some()
}

/// Runs `f` on a thread and fails (instead of hanging) if it does not finish within [`GUARD`].
fn guarded<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(GUARD).expect("the command hung")
}

/// Endless input must be cut at the bound, not read to the end: `/dev/zero` never ends.
#[test]
fn endless_stdin_is_refused_at_the_bound_and_creates_nothing() {
    let site = Site::new();
    let config = site.config();
    for args in [
        vec!["user", "add", "alice", "--role", "viewer"],
        vec!["user", "passwd", "alice"],
    ] {
        let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        let config = config.clone();
        let out = guarded(move || {
            Command::new(env!("CARGO_BIN_EXE_wardenlens"))
                .env_clear()
                .arg("--config")
                .arg(config)
                .args(&args)
                .stdin(fs::File::open("/dev/zero").unwrap())
                .output()
                .unwrap()
        });
        assert_eq!(code(&out), 4, "{}", text(&out.stderr));
        assert!(text(&out.stderr).len() < 4096, "the input is not echoed");
    }
    assert!(!site.db().exists());
}

/// Several `user add` of one name at once: exactly one wins and every other one is the
/// documented duplicate exit 3, never the generic 2 of a constraint or a busy index.
#[test]
fn concurrent_adds_of_one_name_give_one_success_and_the_rest_exit_3() {
    let site = Site::new();
    // Create the index first so no run races the schema creation.
    assert_eq!(code(&site.run_with(&["user", "list"], b"")), 0);
    let mut children: Vec<Child> = ["admin", "viewer", "admin", "viewer"]
        .iter()
        .map(|r| site.spawn_piped(&["user", "add", "alice", "--role", r]))
        .collect();
    // Every child is started before any gets its password, so the hashes run together.
    for c in &mut children {
        c.stdin
            .take()
            .unwrap()
            .write_all(format!("{PW}\n").as_bytes())
            .unwrap();
    }
    let mut codes: Vec<i32> = children
        .into_iter()
        .map(|c| {
            let o = c.wait_with_output().unwrap();
            assert!(!text(&o.stderr).contains(PW));
            code(&o)
        })
        .collect();
    codes.sort_unstable();
    assert_eq!(codes, vec![0, 3, 3, 3]);
    assert_eq!(site.users().len(), 1);
}

/// With every log level on and both log formats, no command prints a password or a hash.
#[test]
fn trace_logging_prints_no_password_and_no_hash() {
    let site = Site::new();
    for format in ["text", "json"] {
        let runs: Vec<(Vec<&str>, String)> = vec![
            (
                vec!["user", "add", "alice", "--role", "admin"],
                format!("{PW}\n"),
            ),
            (
                vec!["user", "add", "alice", "--role", "viewer"],
                format!("{PW2}\n"),
            ),
            (vec!["user", "passwd", "alice"], format!("{PW2}\n")),
            (vec!["user", "passwd", "ghost"], format!("{PW}\n")),
            (vec!["user", "passwd", "alice"], "\u{0}\u{0}\n".to_owned()),
            (vec!["user", "list"], String::new()),
            (
                vec!["user", "role", "alice", "viewer", "--force"],
                String::new(),
            ),
            (vec!["user", "disable", "alice"], String::new()),
            (vec!["user", "delete", "alice"], String::new()),
        ];
        for (args, stdin) in runs {
            let mut full = vec!["--log-format", format];
            full.extend_from_slice(&args);
            let mut child = site
                .command(&full)
                .env("RUST_LOG", "trace")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
            let out = child.wait_with_output().unwrap();
            for stream in [&out.stdout, &out.stderr] {
                let t = text(stream);
                assert!(!t.contains("$argon2"), "{format} {args:?}: {t}");
                assert!(
                    !t.contains(PW) && !t.contains(PW2),
                    "{format} {args:?}: {t}"
                );
            }
        }
    }
}

/// A login that verified the old hash and rehashes after `user passwd` must not put the old
/// password back (the index rewrites only `WHERE password_hash = old`).
#[test]
fn a_stale_login_rehash_after_passwd_does_not_restore_the_old_password() {
    let site = Site::new();
    assert_eq!(code(&site.add("alice", "viewer", PW)), 0);
    let old = site.user("alice").unwrap().password_hash;
    let out = site.run_with(&["user", "passwd", "alice"], format!("{PW2}\n").as_bytes());
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    let changed = site.user("alice").unwrap();
    let rehash = PasswordHash::new(
        "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g",
    )
    .unwrap();
    let outcome = Index::open(&site.db())
        .unwrap()
        .rehash_user_password(&Username::parse("alice").unwrap(), &old, &rehash)
        .unwrap();
    assert_eq!(outcome, ChangeOutcome::NotFound);
    let after = site.user("alice").unwrap();
    assert_eq!(after.password_hash.expose(), changed.password_hash.expose());
    assert_eq!(after.password_changed_at, changed.password_changed_at);
}

/// A disabled user stays disabled through `passwd` and `role`; `delete` then `add` gives a new
/// id, an enabled row and no session of the old row.
#[test]
fn passwd_and_role_do_not_reenable_and_delete_then_add_is_a_new_user() {
    let site = Site::new();
    assert_eq!(code(&site.add("alice", "admin", PW)), 0);
    assert_eq!(code(&site.add("bob", "viewer", PW)), 0);
    let first = site.user("alice").unwrap();
    let b = sign_in(&site, "bob", 9);
    assert_eq!(
        code(&site.run_with(&["user", "disable", "alice", "--force"], b"")),
        0
    );
    let out = site.run_with(&["user", "passwd", "alice"], format!("{PW2}\n").as_bytes());
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(
        code(&site.run_with(&["user", "role", "alice", "viewer"], b"")),
        0
    );
    let a = site.user("alice").unwrap();
    assert!(a.disabled, "passwd or role re-enabled a disabled user");
    assert_eq!(a.role, Role::Viewer);
    assert_eq!(code(&site.run_with(&["user", "delete", "alice"], b"")), 0);
    assert_eq!(code(&site.add("alice", "viewer", PW)), 0);
    let again = site.user("alice").unwrap();
    assert!(!again.disabled);
    assert_ne!(again.id, first.id, "ids are never reused");
    assert!(
        has_session(&site, &b),
        "bob's session is untouched throughout"
    );
}

// ---- the terminal prompt ----

fn pty() -> (fs::File, fs::File) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let name = ptsname(&master, Vec::new()).unwrap();
    let slave = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(std::ffi::OsStr::from_bytes(name.to_bytes()))
        .unwrap();
    (fs::File::from(master), slave)
}

fn echo_on(slave: &fs::File) -> bool {
    use rustix::termios::{LocalModes, tcgetattr};
    tcgetattr(slave)
        .unwrap()
        .local_modes
        .contains(LocalModes::ECHO)
}

// #294: signal echo-restore test moved to #458 (ruled edit)

/// A terminal that ends (Ctrl-D) before the repeat is a read failure, not an accepted password.
#[test]
fn eof_before_the_repeat_prompt_creates_nothing_and_restores_echo() {
    let site = Site::new();
    let (mut master, slave) = pty();
    // One line, then end-of-file (VEOF, ^D, at the start of a line).
    master.write_all(format!("{PW}\n\u{4}").as_bytes()).unwrap();
    let probe = slave.try_clone().unwrap();
    let out = site
        .command(&["user", "add", "alice", "--role", "admin"])
        .stdin(slave)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_ne!(code(&out), 0, "{}", text(&out.stderr));
    assert!(!text(&out.stderr).contains(PW));
    assert!(echo_on(&probe));
    drop(master);
    assert!(!site.db().exists() || site.users().is_empty());
}
