//! #923, adversary round 1: the `user` commands on a disk that is full at any point of the write, and
//! the way back in of `docs/deploy.md`, through the real binary. Synthetic names and passwords only.

#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "tests: a failed setup step is a test failure"
)]

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;
use wardenlens_core::auth_store::NewUser;
use wardenlens_core::session::{LoginInsert, SessionDigest, SessionLimits, SessionRecord};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::{PasswordHash, Role, UserRecord, Username};
use wardenlens_core::user_change::{Actor, LastAdmin, PasswordOrigin};
use wardenlens_index::Index;

const T0: i64 = 1_700_000_000_000;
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

    fn open(&self) -> Index {
        Index::open(&self.dir.path().join("state/index.db")).unwrap()
    }

    /// Runs the binary; no file may grow past `limit` blocks of 512 bytes, if one is given.
    fn run(&self, args: &[&str], stdin: &str, limit: Option<u32>) -> Output {
        let bin = env!("CARGO_BIN_EXE_wardenlens");
        let mut c = match limit {
            None => Command::new(bin),
            Some(n) => {
                // The signal is ignored, so the write fails as on a full disk.
                let mut c = Command::new("/bin/sh");
                let script = format!("trap '' XFSZ; ulimit -f {n}; exec \"$0\" \"$@\"");
                c.args(["-c", &script, bin]);
                c
            }
        };
        let mut child = c
            .env_clear()
            .arg("--config")
            .arg(self.config())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The child may exit before it reads.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn ok(&self, args: &[&str], stdin: &str) -> String {
        let out = self.run(args, stdin, None);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{args:?}: {said}");
        said
    }

    fn user(&self, name: &str) -> Option<UserRecord> {
        let users = self.open().list_users().unwrap();
        users.into_iter().find(|u| u.name.as_str() == name)
    }

    fn add(&self, name: &str, role: Role) {
        let user = NewUser {
            name: Username::parse(name).unwrap(),
            role,
            password_hash: PasswordHash::new("$synthetic").unwrap(),
            password_origin: PasswordOrigin::Generated,
            now: UnixMs::new(T0).unwrap(),
        };
        let host = Actor::CommandLine(LastAdmin::Keep);
        self.open().add_user(&host, &user).unwrap();
    }

    fn sign_in(&self, name: &str, tag: u8) -> SessionDigest {
        let user = self.user(name).unwrap();
        let digest = SessionDigest::from_bytes([tag; 32]);
        let now = UnixMs::new(T0).unwrap();
        let limits = SessionLimits::DEFAULT;
        let login = LoginInsert {
            session: SessionRecord::start(digest.clone(), user.id, now, &limits).unwrap(),
            expected_password_changed_at: user.password_changed_at,
            revoke: None,
        };
        self.open().insert_session_for_login(&login, now).unwrap();
        digest
    }
}

/// The user, whether they are logged in, and nothing in between: a command that fails has changed
/// neither, a command that says it worked has changed both.
#[test]
fn a_disk_that_is_full_at_any_point_leaves_the_old_user_and_login_or_the_new_state_whole() {
    let (mut failed, mut midway) = (0, 0);
    let mut done = 0;
    for args in [
        &["user", "disable", "ann"][..],
        &["user", "delete", "ann"],
        &["user", "role", "ann", "viewer"],
    ] {
        for limit in [1, 9, 17, 25, 33, 41, 49, 65, 4096] {
            let site = Site::new();
            site.add("ann", Role::Admin);
            site.add("ada", Role::Admin);
            let login = site.sign_in("ann", 1);
            let other = site.sign_in("ada", 2);
            let before = format!("{:?}", site.user("ann"));
            // Held open as by the running service, so that the files beside the index exist and the
            // limit is met in the write-ahead log: 9 blocks hold its first page, 17 its second.
            let held = site.open();
            let out = site.run(args, "", Some(limit));
            drop(held);
            let label = format!("{args:?} at {limit}: {:?}", out.status);
            let is_old = format!("{:?}", site.user("ann")) == before;
            let is_in = site.open().find_session(&login).unwrap().is_some();
            assert_eq!(is_old, is_in, "{label}: half a change");
            assert_eq!(out.status.success(), !is_old, "{label}: says otherwise");
            if is_old {
                failed += 1;
                midway += u32::from(limit >= 9);
                assert_eq!(out.status.code(), Some(2), "{label}");
            } else {
                done += 1;
            }
            assert!(site.open().find_session(&other).unwrap().is_some());
            // With room again, the same command works.
            if is_old {
                site.ok(args, "");
                assert!(site.open().find_session(&login).unwrap().is_none());
            }
        }
    }
    assert!(
        midway >= 3 && done >= 3,
        "{failed} failed ({midway} midway), {done} done"
    );
}

/// The table "Users, and the way back in" of `docs/deploy.md`, from the worst case: every admin is
/// gone, disabled, or has a password that nobody knows.
#[test]
fn each_way_back_in_of_the_document_gives_an_active_admin() {
    let is_in = |site: &Site, name: &str| {
        let user = site.user(name).unwrap();
        user.role == Role::Admin && !user.disabled
    };
    // Disabled with --force, then enabled.
    let site = Site::new();
    site.add("ann", Role::Admin);
    site.ok(&["user", "disable", "ann", "--force"], "");
    site.ok(&["user", "enable", "ann"], "");
    assert!(is_in(&site, "ann"));
    // The password is unknown: the host sets one, which then need not be changed.
    site.ok(&["user", "passwd", "ann"], &format!("{PW}\n"));
    let ann = site.user("ann").unwrap();
    assert!(!ann.must_change_password);
    let typed = secrecy::SecretString::from(PW.to_owned());
    assert!(wardenlens_api::verify_stored(&ann.password_hash, &typed));
    // Only a viewer is left.
    site.add("vic", Role::Viewer);
    site.ok(&["user", "delete", "ann", "--force"], "");
    site.ok(&["user", "role", "vic", "admin"], "");
    assert!(is_in(&site, "vic"));
    // Nobody is left at all.
    site.ok(&["user", "delete", "vic", "--force"], "");
    site.ok(
        &["user", "add", "new", "--role", "admin"],
        &format!("{PW}\n"),
    );
    assert!(is_in(&site, "new"));
}

/// The row "no admin is left" names `user role <name> admin` for a user that exists. For one who is
/// disabled that alone lets nobody in, and `user list` shows it.
#[test]
fn a_disabled_user_who_becomes_admin_is_still_shown_as_disabled() {
    let site = Site::new();
    site.add("vic", Role::Viewer);
    site.ok(&["user", "disable", "vic"], "");
    site.ok(&["user", "role", "vic", "admin"], "");
    let out = site.run(&["user", "list"], "", None);
    let list = String::from_utf8(out.stdout).unwrap();
    assert!(list.contains("vic\tadmin\tyes\t"), "{list}");
    // Not an active admin, so nothing stops the next step, and it needs no force.
    site.ok(&["user", "delete", "vic"], "");
}
