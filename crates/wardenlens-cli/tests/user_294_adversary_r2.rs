//! #294 round 2 adversary: `wardenlens user ...` through the real binary on a temporary state
//! directory (the environment is cleared). Synthetic names and passwords only.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml in-tests allowances do not reach them"
)]

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use tempfile::TempDir;
use wardenlens_core::session::{LoginInsert, SessionDigest, SessionLimits, SessionRecord};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::UserRecord;
use wardenlens_index::Index;

const PW: &str = "correct horse battery";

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
    fn run_with(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(stdin);
        child.wait_with_output().unwrap()
    }
    fn run_null(&self, args: &[&str]) -> Output {
        self.command(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    }
    fn add_raw(&self, name: &str, stdin: &[u8]) -> Output {
        self.run_with(&["user", "add", name, "--role", "viewer"], stdin)
    }
    fn user(&self, name: &str) -> Option<UserRecord> {
        Index::open(&self.db())
            .unwrap()
            .list_users()
            .unwrap()
            .into_iter()
            .find(|u| u.name.as_str() == name)
    }
}

fn secret(s: &str) -> secrecy::SecretString {
    secrecy::SecretString::from(s.to_owned())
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
        .insert_session_for_login(&login, now, &SessionLimits::DEFAULT)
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

#[test]
fn a_password_equal_to_a_long_username_is_refused_but_a_near_miss_is_kept_as_typed() {
    let site = Site::new();
    let name = "administrator";
    for input in ["administrator\n", "administrator\r\n", "administrator"] {
        let out = site.add_raw(name, input.as_bytes());
        assert_eq!(code(&out), 4, "{input:?}: {}", text(&out.stderr));
        assert!(!text(&out.stderr).contains("administrator\n"));
    }
    assert!(!site.db().exists(), "a refused password opens nothing");
    // A different text (case, a trailing space) is not the name: accepted, and stored as typed.
    let out = site.add_raw(name, b"Administrator \n");
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    let hash = site.user(name).unwrap().password_hash;
    assert!(wardenlens_api::verify_stored(
        &hash,
        &secret("Administrator ")
    ));
    assert!(!wardenlens_api::verify_stored(
        &hash,
        &secret("Administrator")
    ));
}

#[test]
fn unicode_and_whitespace_passwords_are_stored_byte_exact() {
    let site = Site::new();
    let nfd = "cafe\u{301} cafe\u{301} cafe\u{301}";
    let nfc = "caf\u{e9} caf\u{e9} caf\u{e9}";
    let cases: [(&str, &str); 6] = [
        ("u0", nfd),
        ("u1", "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{202e}abc\u{202c} xyz"),
        ("u2", "\u{1f512}\u{1f511}\u{1f4f7}\u{1f3a5}"),
        ("u3", "\u{feff}bom-prefixed-pw"),
        ("u4", "            "),
        ("u5", "\ttabs\tinside\t"),
    ];
    for (name, pw) in cases {
        let out = site.add_raw(name, format!("{pw}\n").as_bytes());
        assert_eq!(code(&out), 0, "{name}: {}", text(&out.stderr));
        let hash = site.user(name).unwrap().password_hash;
        assert!(wardenlens_api::verify_stored(&hash, &secret(pw)), "{name}");
        assert!(
            !wardenlens_api::verify_stored(&hash, &secret(pw.trim())) || pw.trim() == pw,
            "{name}: whitespace was trimmed"
        );
    }
    // No normalisation: the NFC spelling is a different password.
    let hash = site.user("u0").unwrap().password_hash;
    assert!(!wardenlens_api::verify_stored(&hash, &secret(nfc)));
}

#[test]
fn every_refused_passwd_keeps_the_hash_the_change_time_and_the_sessions() {
    let site = Site::new();
    assert_eq!(
        code(&site.add_raw("alice", format!("{PW}\n").as_bytes())),
        0
    );
    let before = site.user("alice").unwrap();
    let s = sign_in(&site, "alice", 7);
    let over = "p".repeat(257);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty line", b"\n".to_vec()),
        ("crlf only", b"\r\n".to_vec()),
        ("nothing", Vec::new()),
        ("nul", b"twelve chars\0\n".to_vec()),
        ("two lines", format!("{PW}\n{PW}\n").into_bytes()),
        ("not utf8", [PW.as_bytes(), &[0xc3, 0x28], b"\n"].concat()),
        ("over", format!("{over}\n").into_bytes()),
        ("equals name", b"alice\n".to_vec()),
    ];
    for (label, input) in cases {
        let out = site.run_with(&["user", "passwd", "alice"], &input);
        assert_eq!(code(&out), 4, "{label}: {}", text(&out.stderr));
        let now = site.user("alice").unwrap();
        assert_eq!(
            now.password_hash.expose(),
            before.password_hash.expose(),
            "{label}"
        );
        assert_eq!(
            now.password_changed_at, before.password_changed_at,
            "{label}"
        );
        assert!(has_session(&site, &s), "{label}: the session was ended");
    }
    // stdin at EOF (no pipe at all) is refused the same way.
    let out = site.run_null(&["user", "passwd", "alice"]);
    assert_eq!(code(&out), 4, "{}", text(&out.stderr));
    assert!(has_session(&site, &s));
    assert!(wardenlens_api::verify_stored(
        &site.user("alice").unwrap().password_hash,
        &secret(PW)
    ));
}

#[test]
fn passwd_to_the_same_password_still_ends_sessions_and_moves_the_change_time() {
    let site = Site::new();
    assert_eq!(
        code(&site.add_raw("alice", format!("{PW}\n").as_bytes())),
        0
    );
    let before = site.user("alice").unwrap();
    let s = sign_in(&site, "alice", 9);
    let out = site.run_with(&["user", "passwd", "alice"], format!("{PW}\n").as_bytes());
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    let after = site.user("alice").unwrap();
    assert!(!has_session(&site, &s));
    assert!(after.password_changed_at > before.password_changed_at);
    assert_ne!(
        after.password_hash.expose(),
        before.password_hash.expose(),
        "a fresh salt"
    );
    assert!(wardenlens_api::verify_stored(
        &after.password_hash,
        &secret(PW)
    ));
    // Repeated changes in quick succession keep moving the time strictly forward.
    let mut last = after.password_changed_at;
    for _ in 0..3 {
        let out = site.run_with(&["user", "passwd", "alice"], format!("{PW}\n").as_bytes());
        assert_eq!(code(&out), 0);
        let t = site.user("alice").unwrap().password_changed_at;
        assert!(t > last);
        last = t;
    }
}

#[test]
fn usage_errors_are_exit_2_and_open_nothing() {
    let site = Site::new();
    for args in [
        vec!["user"],
        vec!["user", "list", "extra"],
        vec!["user", "add", "alice"],
        vec!["user", "add", "alice", "--role", "Admin"],
        vec!["user", "add", "alice", "--role", "root"],
        vec!["user", "add", "--role", "viewer"],
        vec!["user", "role", "alice"],
        vec!["user", "disable"],
        vec!["user", "frobnicate", "alice"],
        vec!["user", "add", "alice", "bob", "--role", "viewer"],
    ] {
        let out = site.run_with(&args, format!("{PW}\n").as_bytes());
        assert_eq!(code(&out), 2, "{args:?}: {}", text(&out.stderr));
        assert!(!text(&out.stderr).contains(PW) && !text(&out.stdout).contains(PW));
    }
    assert!(!site.db().exists(), "a usage error opens nothing");
}
