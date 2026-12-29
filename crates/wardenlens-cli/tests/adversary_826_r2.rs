//! Adversarial tests for #826 round 2: the mask of a camera and a re-import, through the binary.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml in-tests allowances do not reach them"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;
use wardenlens_index::{Index, Registration};

const PASSWORD: &str = "Zx9-fake-pass-1";
const USER: &str = "fakeuser7";

struct Site {
    dir: TempDir,
}

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for d in ["state", "keys", "in"] {
            let p = dir.path().join(d);
            fs::create_dir(&p).unwrap();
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
    fn p(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
    fn config(&self) -> PathBuf {
        self.p("wardenlens.toml")
    }
    fn xml(&self, body: &str) -> PathBuf {
        let path = self.p("in/objects.xml");
        fs::write(
            &path,
            format!("<objects><cameras>{body}</cameras></objects>"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_wardenlens"));
        c.env_clear()
            .arg("--config")
            .arg(self.config())
            .args(args)
            .stdin(Stdio::null());
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    fn import(&self, at: &str) {
        let file = self.camera(at);
        let out = self.run(&["import", "agentdvr", file.to_str().unwrap()]);
        assert!(out.status.success(), "{at}: {}", text(&out.stderr));
        assert!(
            !text(&out.stdout).contains("skipped"),
            "{at}: {}",
            text(&out.stdout)
        );
    }
    fn camera(&self, at: &str) -> PathBuf {
        self.xml(&format!(
            "<camera id=\"1\" name=\"A\"><settings><videosourcestring>rtsp://{at}</videosourcestring>\
             <login>{USER}</login><password>{PASSWORD}</password></settings></camera>"
        ))
    }
    fn index(&self) -> Index {
        Index::open(&self.p("state/index.db")).unwrap()
    }
    fn init_key(&self) {
        let out = self.run(&["secrets", "init"]);
        assert!(out.status.success(), "{}", text(&out.stderr));
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn registration(index: &Index) -> Registration {
    let cameras = index.list_cameras(&[]).unwrap();
    cameras.first().unwrap().registration()
}

/// Every form of a host, read from the file and compared with the vault, is the same host the next
/// time: an ordinary re-import never costs the mask.
#[test]
fn a_reimport_of_an_unchanged_host_in_any_form_keeps_the_mask() {
    for at in [
        "192.0.2.5/s",
        "192.0.2.5:554/s",
        "Cam-A.Example:8554/s",
        "[2001:db8::5]/s",
        "[2001:DB8:0:0::5]:8554/s",
        "fakeuser7:Zx9-fake-pass-1@192.0.2.5/s",
    ] {
        let site = Site::new();
        site.init_key();
        site.import(at);
        let mut index = site.index();
        let of = registration(&index);
        index.save_learned_mask(&of, b"learned").unwrap();
        for _ in 0..2 {
            site.import(at);
            assert_eq!(registration(&index), of, "{at}");
            assert_eq!(
                index.learned_mask(&of).unwrap().unwrap(),
                b"learned",
                "{at}"
            );
        }
    }
}
