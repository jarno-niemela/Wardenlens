//! #294: `wardenlens user ...` and `token create --role` through the real binary, on a temporary
//! state directory (the environment is cleared, so nothing of the user's real index, config or
//! vault is read). Synthetic names and passwords only.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml in-tests allowances do not reach them"
)]

use std::fs;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use tempfile::TempDir;
use wardenlens_core::session::{LoginInsert, SessionDigest, SessionLimits, SessionRecord};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{Role, UserRecord, Username};
use wardenlens_core::user_change::{Actor, LastAdmin, PasswordOrigin, UserChange, UserRef};
use wardenlens_index::Index;

/// The command line without `--force`.
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);

const PW: &str = "correct horse battery";
const PW2: &str = "another long password";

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
    /// Runs with `stdin` bytes on a pipe.
    fn run_with(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The child may exit before reading (a refused argument); that is not a test failure.
        let _ = child.stdin.take().unwrap().write_all(stdin);
        child.wait_with_output().unwrap()
    }
    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, b"")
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

/// Opens a session for `name` as a login would, and returns its digest.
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

/// Nothing a command printed may hold a password or a hash.
fn assert_no_secret(o: &Output, secrets: &[&str]) {
    for stream in [&o.stdout, &o.stderr] {
        let t = text(stream);
        assert!(!t.contains("$argon2"), "a hash was printed: {t}");
        for s in secrets {
            assert!(!t.contains(s), "a password was printed: {t}");
        }
    }
}

#[test]
fn add_then_list_shows_name_and_role_and_no_hash() {
    let site = Site::new();
    let out = site.add("alice", "admin", PW);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(out.stdout, b"", "add prints nothing on stdout");
    assert_no_secret(&out, &[PW]);
    let out = site.add("bob", "viewer", PW2);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));

    let list = site.run(&["user", "list"]);
    assert_eq!(code(&list), 0, "{}", text(&list.stderr));
    assert_no_secret(&list, &[PW, PW2]);
    let stdout = text(&list.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "name\trole\tdisabled\tcreated");
    assert_eq!(lines.len(), 3, "{stdout}");
    let a: Vec<&str> = lines[1].split('\t').collect();
    assert_eq!(&a[..3], ["alice", "admin", "no"]);
    assert!(a[3].ends_with('Z') && a[3].len() == 20, "{}", a[3]);
    let b: Vec<&str> = lines[2].split('\t').collect();
    assert_eq!(&b[..3], ["bob", "viewer", "no"]);
    assert_eq!(list.stderr, b"");
}

#[test]
fn list_of_an_empty_index_is_just_the_header() {
    let site = Site::new();
    let out = site.run(&["user", "list"]);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "name\trole\tdisabled\tcreated\n");
}

#[test]
fn a_cli_user_has_an_argon2id_hash_at_the_login_cost() {
    // The same codec and cost as a login (ADR 0009 section 2.4); the api crate's own test checks
    // that the production codec accepts such a hash as current.
    let site = Site::new();
    assert_eq!(code(&site.add("alice", "viewer", PW)), 0);
    let hash = site.user("alice").unwrap().password_hash;
    assert!(
        hash.expose().starts_with("$argon2id$v=19$m=65536,t=3,p=1$"),
        "the stored hash has the ADR parameters"
    );
    assert!(!hash.expose().contains(PW));
    // The hash is of the password that was typed, not of any other.
    assert!(wardenlens_api::verify_stored(&hash, &secret(PW)));
    assert!(!wardenlens_api::verify_stored(&hash, &secret(PW2)));
}

#[test]
fn a_duplicate_add_has_its_own_exit_code_and_changes_nothing() {
    let site = Site::new();
    assert_eq!(code(&site.add("alice", "admin", PW)), 0);
    let before = site.user("alice").unwrap();
    let out = site.add("alice", "viewer", PW2);
    assert_eq!(code(&out), 3, "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("already exists"));
    assert_no_secret(&out, &[PW, PW2]);
    let after = site.user("alice").unwrap();
    assert_eq!(after.role, Role::Admin);
    assert_eq!(after.password_hash.expose(), before.password_hash.expose());
    assert_eq!(site.users().len(), 1);
}

#[test]
fn an_unknown_user_is_exit_1_for_every_command_that_names_one() {
    let site = Site::new();
    for (args, stdin) in [
        (vec!["user", "passwd", "ghost"], format!("{PW}\n")),
        (vec!["user", "disable", "ghost"], String::new()),
        (vec!["user", "enable", "ghost"], String::new()),
        (vec!["user", "delete", "ghost"], String::new()),
        (vec!["user", "role", "ghost", "admin"], String::new()),
    ] {
        let out = site.run_with(&args, stdin.as_bytes());
        assert_eq!(code(&out), 1, "{args:?}: {}", text(&out.stderr));
        assert!(text(&out.stderr).contains("no user named ghost"));
        assert_no_secret(&out, &[PW]);
    }
    assert!(site.users().is_empty());
}

#[test]
fn an_invalid_name_is_exit_4_for_every_command_that_names_one() {
    let site = Site::new();
    for bad in ["Alice", "", ".a", "_a", "a b", &"a".repeat(33), "al\u{e9}"] {
        for args in [
            vec!["user", "add", bad, "--role", "viewer"],
            vec!["user", "passwd", bad],
            vec!["user", "disable", bad],
            vec!["user", "enable", bad],
            vec!["user", "delete", bad],
            vec!["user", "role", bad, "admin"],
        ] {
            let out = site.run_with(&args, format!("{PW}\n").as_bytes());
            assert_eq!(code(&out), 4, "{args:?}: {}", text(&out.stderr));
            assert!(text(&out.stderr).contains("invalid user name"));
        }
    }
    assert!(!site.db().exists(), "a bad name opens nothing");
}

#[test]
fn password_table_of_invalid_inputs_is_exit_4_and_creates_nothing() {
    let site = Site::new();
    let over = "p".repeat(257);
    let way_over = "p".repeat(100_000);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", b"\n".to_vec()),
        ("no input", Vec::new()),
        ("short", b"elevenchars\n".to_vec()),
        ("equals name", b"alice\n".to_vec()),
        ("nul", b"twelve chars\0\n".to_vec()),
        ("two lines", format!("{PW}\nsecond\n").into_bytes()),
        ("blank second line", format!("{PW}\n\n").into_bytes()),
        ("not utf8", vec![0xff; 20]),
        ("over 256", format!("{over}\n").into_bytes()),
        ("huge", format!("{way_over}\n").into_bytes()),
    ];
    for (label, stdin) in cases {
        for args in [
            ["user", "add", "alice", "--role", "viewer"].as_slice(),
            ["user", "passwd", "alice"].as_slice(),
        ] {
            let out = site.run_with(args, &stdin);
            assert_eq!(code(&out), 4, "{label} {args:?}: {}", text(&out.stderr));
            assert_no_secret(&out, &[&over, PW]);
            assert!(!text(&out.stderr).contains(&way_over));
        }
    }
    assert!(!site.db().exists(), "a bad password opens nothing");
}

#[test]
fn password_length_bounds_are_inclusive_and_in_bytes() {
    let site = Site::new();
    for (i, pw) in [
        "p".repeat(12),
        "p".repeat(256),
        "\u{e9}".repeat(6),
        "\u{e9}".repeat(128),
    ]
    .iter()
    .enumerate()
    {
        let name = format!("user{i}");
        let out = site.add(&name, "viewer", pw);
        assert_eq!(code(&out), 0, "{i}: {}", text(&out.stderr));
    }
    assert_eq!(code(&site.add("user9", "viewer", &"p".repeat(11))), 4);
    assert_eq!(code(&site.add("user8", "viewer", &"\u{e9}".repeat(129))), 4);
}

#[test]
fn a_password_is_never_an_argument() {
    let site = Site::new();
    let secret = "argv-secret-password";
    for args in [
        vec![
            "user",
            "add",
            "alice",
            "--role",
            "viewer",
            "--password",
            secret,
        ],
        vec![
            "user",
            "add",
            "alice",
            "--role",
            "viewer",
            "--password=argv-secret-password",
        ],
        vec!["user", "add", "alice", "--role", "viewer", secret],
        vec!["user", "passwd", "alice", secret],
        vec!["user", "passwd", "alice", "--password", secret],
    ] {
        let out = site.run_with(&args, format!("{PW}\n").as_bytes());
        assert_eq!(code(&out), 2, "{args:?}: {}", text(&out.stderr));
        assert_no_secret(&out, &[secret, PW]);
    }
    assert!(!site.db().exists(), "nothing was created");
    let help = site.run(&["user", "add", "--help"]);
    assert!(!text(&help.stdout).to_lowercase().contains("--password"));
}

#[test]
fn stdin_with_one_trailing_newline_is_accepted_once() {
    let site = Site::new();
    for (i, input) in [format!("{PW}\n"), format!("{PW}\r\n"), PW.to_owned()]
        .iter()
        .enumerate()
    {
        let out = site.run_with(
            &["user", "add", &format!("user{i}"), "--role", "viewer"],
            input.as_bytes(),
        );
        assert_eq!(code(&out), 0, "{i}: {}", text(&out.stderr));
        // Whatever the line ending, the stored hash is of the text without it.
        let hash = site.user(&format!("user{i}")).unwrap().password_hash;
        assert!(wardenlens_api::verify_stored(&hash, &secret(PW)), "{i}");
    }
    assert_eq!(site.users().len(), 3);
    // Exactly one newline is removed: a second one is a second line.
    let out = site.run_with(
        &["user", "add", "user9", "--role", "viewer"],
        format!("{PW}\n\n").as_bytes(),
    );
    assert_eq!(code(&out), 4);
    // A lone carriage return is not a line ending: it is part of the password (still 12+ bytes).
    let out = site.run_with(
        &["user", "add", "user8", "--role", "viewer"],
        format!("{PW}\r").as_bytes(),
    );
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
}

#[test]
fn the_longest_password_is_hashed_as_typed_with_or_without_a_line_ending() {
    // A 256-byte password with its newline is inside the piped limit; each form stores a hash of
    // exactly the 256 bytes (not of a stripped or extended text).
    let site = Site::new();
    let pw = "p".repeat(256);
    assert_eq!(code(&site.add("alice", "viewer", &pw)), 0);
    assert!(wardenlens_api::verify_stored(
        &site.user("alice").unwrap().password_hash,
        &secret(&pw)
    ));
    for input in [format!("{pw}\n"), format!("{pw}\r\n"), pw.clone()] {
        let out = site.run_with(&["user", "passwd", "alice"], input.as_bytes());
        assert_eq!(code(&out), 0, "{}", text(&out.stderr));
        let hash = site.user("alice").unwrap().password_hash;
        assert!(wardenlens_api::verify_stored(&hash, &secret(&pw)));
        assert!(!wardenlens_api::verify_stored(
            &hash,
            &secret(&"p".repeat(255))
        ));
    }
}

#[test]
fn disable_removes_the_users_sessions_and_only_theirs() {
    let site = Site::new();
    assert_eq!(code(&site.add("alice", "admin", PW)), 0);
    assert_eq!(code(&site.add("bob", "viewer", PW2)), 0);
    let a1 = sign_in(&site, "alice", 1);
    let a2 = sign_in(&site, "alice", 2);
    let b1 = sign_in(&site, "bob", 3);
    let out = site.run(&["user", "disable", "alice", "--force"]);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert!(!has_session(&site, &a1) && !has_session(&site, &a2));
    assert!(has_session(&site, &b1), "another user's session stays");
    assert!(site.user("alice").unwrap().disabled);
    assert!(!site.user("bob").unwrap().disabled);
    let list = text(&site.run(&["user", "list"]).stdout);
    assert!(list.contains("alice\tadmin\tyes\t"), "{list}");
    // Disabling twice is a success: the user exists.
    assert_eq!(code(&site.run(&["user", "disable", "alice"])), 0);
}

#[test]
fn passwd_replaces_the_hash_ends_sessions_and_moves_the_change_time_forward() {
    let site = Site::new();
    assert_eq!(code(&site.add("alice", "viewer", PW)), 0);
    assert_eq!(code(&site.add("bob", "viewer", PW)), 0);
    let before = site.user("alice").unwrap();
    let a = sign_in(&site, "alice", 1);
    let b = sign_in(&site, "bob", 2);
    let out = site.run_with(&["user", "passwd", "alice"], format!("{PW2}\n").as_bytes());
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_no_secret(&out, &[PW, PW2]);
    let after = site.user("alice").unwrap();
    assert_ne!(after.password_hash.expose(), before.password_hash.expose());
    assert!(wardenlens_api::verify_stored(
        &before.password_hash,
        &secret(PW)
    ));
    assert!(wardenlens_api::verify_stored(
        &after.password_hash,
        &secret(PW2)
    ));
    assert!(!wardenlens_api::verify_stored(
        &after.password_hash,
        &secret(PW)
    ));
    assert!(after.password_changed_at > before.password_changed_at);
    assert_eq!(after.created_at, before.created_at);
    assert!(!has_session(&site, &a));
    assert!(has_session(&site, &b));
    // A refused password changes nothing and keeps the sessions.
    let c = sign_in(&site, "alice", 3);
    let out = site.run_with(&["user", "passwd", "alice"], b"short\n");
    assert_eq!(code(&out), 4);
    assert!(has_session(&site, &c));
    assert_eq!(
        site.user("alice").unwrap().password_hash.expose(),
        after.password_hash.expose()
    );
}

#[test]
fn delete_removes_the_user_and_sessions_and_role_changes_the_role() {
    let site = Site::new();
    assert_eq!(code(&site.add("alice", "viewer", PW)), 0);
    assert_eq!(code(&site.add("bob", "viewer", PW)), 0);
    let a = sign_in(&site, "alice", 1);
    let b = sign_in(&site, "bob", 2);
    let out = site.run(&["user", "role", "alice", "admin"]);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(site.user("alice").unwrap().role, Role::Admin);
    assert!(!has_session(&site, &a), "a role change ends the session");
    assert!(has_session(&site, &b), "and only that user's");
    assert!(text(&out.stderr).contains("alice is now admin; ended its sessions"));
    let a = sign_in(&site, "alice", 3);
    // The same role again ends nothing and does not say so.
    let out = site.run(&["user", "role", "alice", "admin"]);
    assert_eq!(code(&out), 0);
    assert!(text(&out.stderr).contains("alice already is admin; nothing changed"));
    assert!(has_session(&site, &a));
    assert_eq!(code(&site.run(&["user", "delete", "alice", "--force"])), 0);
    assert!(site.user("alice").is_none());
    assert!(site.user("bob").is_some());
    assert!(!has_session(&site, &a));
    // The name is free again.
    assert_eq!(code(&site.add("alice", "viewer", PW)), 0);
    assert_eq!(code(&site.run(&["user", "role", "alice", "owner"])), 2);
}

/// Exit code 5 and a text that says what to do; `--force` does it (ADR 0020 section 4).
#[test]
fn taking_away_the_last_active_admin_needs_force() {
    let commands: [&[&str]; 3] = [
        &["user", "disable", "alice"],
        &["user", "delete", "alice"],
        &["user", "role", "alice", "viewer"],
    ];
    for args in commands {
        let site = Site::new();
        assert_eq!(code(&site.add("alice", "admin", PW)), 0);
        let alice = sign_in(&site, "alice", 1);
        let out = site.run(args);
        assert_eq!(code(&out), 5, "{args:?}: {}", text(&out.stderr));
        let said = text(&out.stderr);
        assert!(said.contains("alice is the last active admin"), "{said}");
        assert!(said.contains("--force"), "{said}");
        let kept = site.user("alice").unwrap();
        assert!(kept.role == Role::Admin && !kept.disabled);
        assert!(has_session(&site, &alice));
        let out = site.run(&[args, &["--force"]].concat());
        assert_eq!(code(&out), 0, "{args:?}: {}", text(&out.stderr));
        let left = site.user("alice");
        assert!(left.is_none_or(|u| u.disabled || u.role == Role::Viewer));
        assert!(!has_session(&site, &alice));
        // The way back in needs no admin and no force.
        assert_eq!(code(&site.add("bob", "viewer", PW)), 0);
        assert_eq!(code(&site.run(&["user", "role", "bob", "admin"])), 0);
    }
}

/// Two commands at once, each allowed on its own, never both.
#[test]
fn two_commands_at_once_leave_one_active_admin() {
    let site = Site::new();
    fill(&site, &[("alice", Role::Admin), ("bob", Role::Admin)]);
    for _ in 0..5 {
        let children: Vec<_> = ["alice", "bob"]
            .iter()
            .map(|name| {
                site.command(&["user", "disable", name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let mut codes: Vec<i32> = children
            .into_iter()
            .map(|mut c| c.wait().unwrap().code().unwrap())
            .collect();
        codes.sort_unstable();
        assert_eq!(codes, [0, 5]);
        assert_eq!(site.users().iter().filter(|u| !u.disabled).count(), 1);
        for name in ["alice", "bob"] {
            assert_eq!(code(&site.run(&["user", "enable", name])), 0);
        }
    }
}

#[test]
fn enable_lets_the_user_in_again_and_says_when_there_was_nothing_to_do() {
    let site = Site::new();
    fill(&site, &[("alice", Role::Admin), ("bob", Role::Viewer)]);
    let before = site.user("bob").unwrap();
    assert_eq!(code(&site.run(&["user", "disable", "bob"])), 0);
    let out = site.run(&["user", "enable", "bob"]);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("enabled bob"));
    let after = site.user("bob").unwrap();
    assert!(!after.disabled);
    assert_eq!(after.password_hash.expose(), before.password_hash.expose());
    let bob = sign_in(&site, "bob", 1);
    assert!(has_session(&site, &bob));
    let out = site.run(&["user", "enable", "bob"]);
    assert_eq!(code(&out), 0);
    assert!(text(&out.stderr).contains("bob is not disabled; nothing changed"));
    assert!(has_session(&site, &bob));
    // It takes nobody's rights away, so it has no `--force`.
    assert_eq!(code(&site.run(&["user", "enable", "bob", "--force"])), 2);
}

/// A password that a person typed on the host stays: `add` sets no mark and `passwd` clears it.
#[test]
fn a_typed_password_need_not_be_changed() {
    let site = Site::new();
    assert_eq!(code(&site.add("bob", "viewer", PW)), 0);
    assert!(!site.user("bob").unwrap().must_change_password);
    let hash = site.user("bob").unwrap().password_hash;
    Index::open(&site.db())
        .unwrap()
        .change_user(
            &HOST,
            &UserRef::Name(Username::parse("bob").unwrap()),
            &UserChange::Password {
                hash,
                origin: PasswordOrigin::Generated,
            },
            UnixMs::new(now_ms()).unwrap(),
        )
        .unwrap();
    assert!(site.user("bob").unwrap().must_change_password);
    let out = site.run_with(&["user", "passwd", "bob"], format!("{PW2}\n").as_bytes());
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert!(!site.user("bob").unwrap().must_change_password);
}

/// Adds users through the library, with a hash that nobody can log in with.
fn fill(site: &Site, users: &[(&str, Role)]) {
    let mut index = Index::open(&site.db()).unwrap();
    for (name, role) in users {
        index
            .add_user(
                &HOST,
                &wardenlens_core::auth_store::NewUser {
                    name: Username::parse(name).unwrap(),
                    role: *role,
                    password_hash: wardenlens_core::user::PasswordHash::new("$x").unwrap(),
                    password_origin: PasswordOrigin::Chosen,
                    now: UnixMs::new(now_ms()).unwrap(),
                },
            )
            .unwrap();
    }
}

#[test]
fn the_user_limit_is_exit_2() {
    let site = Site::new();
    // Fill the table through the library (64 hashes through the CLI would take 13 seconds).
    {
        let mut index = Index::open(&site.db()).unwrap();
        let hash = wardenlens_core::user::PasswordHash::new("$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g").unwrap();
        for i in 0..wardenlens_core::user::MAX_USERS {
            index
                .add_user(
                    &HOST,
                    &wardenlens_core::auth_store::NewUser {
                        name: Username::parse(&format!("u{i}")).unwrap(),
                        role: Role::Viewer,
                        password_hash: hash.clone(),
                        now: UnixMs::new(now_ms()).unwrap(),
                        password_origin: PasswordOrigin::Chosen,
                    },
                )
                .unwrap();
        }
    }
    let out = site.add("one-too-many", "viewer", PW);
    assert_eq!(code(&out), 2, "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("user limit"));
}

#[test]
fn a_bad_config_is_exit_1_and_a_missing_one_is_exit_2() {
    let site = Site::new();
    fs::write(site.config(), "not toml [[[").unwrap();
    assert_eq!(code(&site.run(&["user", "list"])), 1);
    fs::remove_file(site.config()).unwrap();
    assert_eq!(code(&site.run(&["user", "list"])), 2);
}

// ---- the terminal prompt ----

fn pty() -> (std::fs::File, std::fs::File) {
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
    (std::fs::File::from(master), slave)
}

/// Longest a terminal conversation may take before the child is killed, so a regression fails
/// the test instead of hanging it.
const GUARD: std::time::Duration = std::time::Duration::from_secs(30);

fn echo_on(slave: &std::fs::File) -> bool {
    use rustix::termios::{LocalModes, tcgetattr};
    tcgetattr(slave)
        .unwrap()
        .local_modes
        .contains(LocalModes::ECHO)
}

/// Reads stderr until it ends with `prompt`, then waits until the child has turned echo off, so
/// the line typed next could only be echoed if the command failed to turn echo off. False if the
/// child ended first.
fn wait_for_prompt(
    stderr: &mut std::process::ChildStderr,
    seen: &mut Vec<u8>,
    prompt: &[u8],
    probe: &std::fs::File,
) -> bool {
    use std::io::Read as _;
    let mut byte = [0_u8; 1];
    while !seen.ends_with(prompt) {
        if stderr.read(&mut byte).unwrap() == 0 {
            return false;
        }
        seen.push(byte[0]);
    }
    let start = std::time::Instant::now();
    while echo_on(probe) {
        if start.elapsed() > std::time::Duration::from_secs(10) {
            // The command never turned echo off: stop here; the watchdog ends the child.
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    true
}

/// Runs on a terminal: each of `lines` is typed only after the next prompt has appeared and
/// echo is off. Returns the output and everything the terminal echoed back (read from the master
/// side). A watchdog kills the child after [`GUARD`].
fn run_on_terminal(site: &Site, args: &[&str], lines: &[&str]) -> (Output, Vec<u8>) {
    use rustix::process::{Pid, Signal, kill_process};
    use std::io::Read as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut master, slave) = pty();
    let probe = slave.try_clone().unwrap();
    let mut child = site
        .command(args)
        .stdin(slave)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let done = Arc::clone(&done);
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while start.elapsed() < GUARD {
                if done.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let _ = kill_process(pid, Signal::KILL);
        })
    };
    let mut stderr = child.stderr.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut seen = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let prompt: &[u8] = if i == 0 {
            b"password: "
        } else {
            b"repeat password: "
        };
        if !wait_for_prompt(&mut stderr, &mut seen, prompt, &probe) {
            break;
        }
        master.write_all(format!("{line}\n").as_bytes()).unwrap();
    }
    let mut rest = Vec::new();
    stderr.read_to_end(&mut rest).unwrap();
    seen.extend(rest);
    let mut out = Vec::new();
    stdout.read_to_end(&mut out).unwrap();
    let status = child.wait().unwrap();
    done.store(true, Ordering::SeqCst);
    watchdog.join().unwrap();
    assert!(
        status.code().is_some(),
        "the conversation was killed by the watchdog: {status:?}"
    );
    assert!(echo_on(&probe), "echo is back on after the command");
    // What the terminal echoed: read what is queued without blocking.
    rustix::fs::fcntl_setfl(&master, rustix::fs::OFlags::NONBLOCK).unwrap();
    let mut echoed = Vec::new();
    let _ = master.read_to_end(&mut echoed);
    (
        Output {
            status,
            stdout: out,
            stderr: seen,
        },
        echoed,
    )
}

fn assert_not_echoed(echoed: &[u8], secrets: &[&str]) {
    let echoed = text(echoed);
    for s in secrets {
        assert!(!echoed.contains(s), "the terminal echoed a password");
    }
}

#[test]
fn a_terminal_asks_twice_and_the_two_must_match() {
    let site = Site::new();
    let (out, echoed) = run_on_terminal(
        &site,
        &["user", "add", "alice", "--role", "viewer"],
        &[PW, PW],
    );
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_eq!(out.stdout, b"", "the prompt is on stderr");
    let err = text(&out.stderr);
    assert!(
        err.contains("password: ") && err.contains("repeat password: "),
        "{err}"
    );
    assert_no_secret(&out, &[PW]);
    assert_not_echoed(&echoed, &[PW]);
    assert!(wardenlens_api::verify_stored(
        &site.user("alice").unwrap().password_hash,
        &secret(PW)
    ));

    let (out, echoed) = run_on_terminal(
        &site,
        &["user", "add", "bob", "--role", "viewer"],
        &[PW, PW2],
    );
    assert_eq!(code(&out), 4, "{}", text(&out.stderr));
    assert_no_secret(&out, &[PW, PW2]);
    assert_not_echoed(&echoed, &[PW, PW2]);
    assert!(site.user("bob").is_none());

    // The first entry is checked against the rules too (matching but too short).
    let (out, _) = run_on_terminal(&site, &["user", "passwd", "alice"], &["short", "short"]);
    assert_eq!(code(&out), 4, "{}", text(&out.stderr));
    // And a passwd through the terminal works, and stores what was typed.
    let (out, echoed) = run_on_terminal(&site, &["user", "passwd", "alice"], &[PW2, PW2]);
    assert_eq!(code(&out), 0, "{}", text(&out.stderr));
    assert_not_echoed(&echoed, &[PW2]);
    let hash = site.user("alice").unwrap().password_hash;
    assert!(wardenlens_api::verify_stored(&hash, &secret(PW2)));
    assert!(!wardenlens_api::verify_stored(&hash, &secret(PW)));
}

// ---- tokens ----

fn token_roles(site: &Site) -> Vec<(String, Role)> {
    Index::open(&site.db())
        .unwrap()
        .list_tokens()
        .unwrap()
        .into_iter()
        .map(|t| (t.name.as_str().to_owned(), t.role))
        .collect()
}

#[test]
fn token_create_stores_the_role_and_defaults_to_viewer() {
    let site = Site::new();
    for args in [
        vec!["token", "create", "--name", "v", "--role", "viewer"],
        vec!["token", "create", "--name", "d"],
        vec!["token", "create", "--name", "a", "--role", "admin"],
    ] {
        let out = site.run(&args);
        assert_eq!(code(&out), 0, "{args:?}: {}", text(&out.stderr));
    }
    let roles = token_roles(&site);
    assert_eq!(
        roles,
        vec![
            ("v".to_owned(), Role::Viewer),
            ("d".to_owned(), Role::Viewer),
            ("a".to_owned(), Role::Admin)
        ]
    );
    let out = site.run(&["token", "create", "--name", "x", "--role", "root"]);
    assert_eq!(code(&out), 2);
    assert_eq!(token_roles(&site).len(), 3, "a bad role creates nothing");
}

#[test]
fn token_list_shows_the_role() {
    let site = Site::new();
    for (n, r) in [("v", "viewer"), ("a", "admin")] {
        assert_eq!(
            code(&site.run(&["token", "create", "--name", n, "--role", r])),
            0
        );
    }
    let out = site.run(&["token", "list"]);
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "id\tname\tcreated\tlast used\trevoked\trole");
    let cols: Vec<&str> = lines[1].split('\t').collect();
    assert_eq!((cols[1], cols[5]), ("v", "viewer"));
    let cols: Vec<&str> = lines[2].split('\t').collect();
    assert_eq!((cols[1], cols[5]), ("a", "admin"));
}
