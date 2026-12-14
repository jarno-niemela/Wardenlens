//! #295: `wardenlens serve` with TLS through the real binary. A synthetic temporary site and
//! synthetic certificates only; the environment is cleared, so nothing of the user's
//! `~/.config`, `~/.local/share`, `/etc/wardenlens` or vault is read. Everything is on loopback.
//!
//! The listener's behaviour on the wire (ALPN, the handshake bounds, the cap) is covered by the
//! in-crate tests of `wiring`; these are the start-up refusals, HTTPS from outside the process, and the
//! signals.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns; a panic is a failure; small synthetic durations"
)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;
use wardenlens_tls::testing::TestClient;

/// Longer than anything here runs: only a hang reaches it.
const GUARD: Duration = Duration::from_secs(30);

struct Pki {
    ca_pem: String,
    issuer: Issuer<'static, KeyPair>,
}

struct Leaf {
    cert: String,
    key: String,
}

impl Pki {
    fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "wardenlens test CA");
        let ca_pem = params.self_signed(&key).unwrap().pem();
        Self {
            ca_pem,
            issuer: Issuer::new(params, key),
        }
    }

    fn leaf(&self) -> Leaf {
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["127.0.0.1".to_owned()])
            .unwrap()
            .signed_by(&key, &self.issuer)
            .unwrap();
        Leaf {
            cert: cert.pem(),
            key: key.serialize_pem(),
        }
    }
}

fn write_file(path: &Path, text: &str, mode: u32) {
    let _ = fs::remove_file(path);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .unwrap();
    f.write_all(text.as_bytes()).unwrap();
    drop(f);
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct Site {
    dir: TempDir,
    port: u16,
    pki: Pki,
}

impl Site {
    /// A site with the key file made, a certificate and key in `tls/`, and TLS configured.
    fn new() -> Self {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let dir = tempfile::tempdir().unwrap();
        for d in [".", "state", "keys", "hot", "tls"] {
            let p = dir.path().join(d);
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let site = Self {
            dir,
            port,
            pki: Pki::new(),
        };
        let t = site.dir.path().display().to_string();
        let config = site.config();
        write_file(
            &config,
            &format!(
                "[api]\nlisten = \"127.0.0.1:{port}\"\ntls_cert_file = \"{t}/tls/cert.pem\"\n\
                 tls_key_file = \"{t}/tls/key.pem\"\n[storage]\nhot_root = \"{t}/hot\"\n\
                 archive_root = \"{t}/no-such-archive\"\n[database]\npath = \"{t}/state/index.db\"\n\
                 [secrets]\nkey_file = \"{t}/keys/secrets.key\"\n"
            ),
            0o600,
        );
        site.install(&site.pki.leaf());
        assert!(site.run(&["secrets", "init"]).status.success());
        site
    }

    fn cert(&self) -> PathBuf {
        self.dir.path().join("tls/cert.pem")
    }

    fn key(&self) -> PathBuf {
        self.dir.path().join("tls/key.pem")
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("wardenlens.toml")
    }

    /// Puts `leaf` in place as a certificate renewal tool does: new files, renamed over the old.
    fn install(&self, leaf: &Leaf) {
        for (path, text, mode) in [
            (self.cert(), &leaf.cert, 0o644),
            (self.key(), &leaf.key, 0o600),
        ] {
            let tmp = path.with_extension("new");
            write_file(&tmp, text, mode);
            fs::rename(&tmp, &path).unwrap();
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_wardenlens"));
        c.env_clear().arg("--config").arg(self.config()).args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).stdin(Stdio::null()).output().unwrap()
    }

    fn serve(&self) -> Service {
        Service(Some(
            self.command(&["serve"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ))
    }

    /// `GET /api/v1/health` over HTTPS (HTTP/1.1); the status line.
    fn https_health(&self) -> Option<String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let tcp = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
                .await
                .ok()?;
            let client = TestClient::hybrid_first(self.pki.ca_pem.as_bytes(), "127.0.0.1")
                .unwrap()
                .with_alpn(&[b"http/1.1"]);
            let mut tls = client.connect(tcp).await.ok()?;
            tls.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                .await
                .ok()?;
            let mut out = Vec::new();
            let _ = tls.read_to_end(&mut out).await;
            String::from_utf8_lossy(&out)
                .lines()
                .next()
                .map(str::to_owned)
        })
    }

    fn wait_up(&self, child: &mut Child) {
        let end = Instant::now() + GUARD;
        while Instant::now() < end {
            assert!(child.try_wait().unwrap().is_none(), "serve exited early");
            if self.https_health().is_some_and(|l| l.contains("200")) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the API did not come up");
    }
}

/// A running `serve`, killed if a failed assertion unwinds past it.
struct Service(Option<Child>);

impl Service {
    fn child(&mut self) -> &mut Child {
        self.0.as_mut().unwrap()
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_exit(child: &mut Child, within: Duration) -> i32 {
    let at = Instant::now();
    while at.elapsed() < within {
        if let Some(st) = child.try_wait().unwrap() {
            return st.code().unwrap_or(-1);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    panic!("serve did not exit within {within:?}");
}

fn signal(child: &Child, sig: Signal) {
    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    kill_process(pid, sig).unwrap();
}

/// The lines the service writes to stderr, read by a thread so that a test can wait for one.
struct Log {
    lines: std::sync::mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl Log {
    fn of(child: &mut Child) -> Self {
        use std::io::BufRead;
        let (tx, lines) = std::sync::mpsc::channel();
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            lines,
            seen: Vec::new(),
        }
    }

    /// Waits (a hang guard on the real clock) until a line contains `what`.
    fn wait_for(&mut self, what: &str) {
        while !self.seen.iter().any(|l| l.contains(what)) {
            let line = self
                .lines
                .recv_timeout(GUARD)
                .unwrap_or_else(|_| panic!("no log line with {what:?}; saw {:?}", self.seen));
            self.seen.push(line);
        }
    }

    /// Everything until the process closed stderr.
    fn rest(mut self) -> String {
        self.seen.extend(self.lines.iter());
        self.seen.join("\n")
    }
}

fn stderr_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Criterion 3: a key readable by group or others is refused at start-up, exit 2, with an error
/// that names the key's path and the rule, and none of its content; nothing is bound.
#[test]
fn a_key_readable_by_group_or_others_is_refused_at_startup_naming_its_path_and_not_its_content() {
    let site = Site::new();
    let leaf = site.pki.leaf();
    site.install(&leaf);
    for mode in [0o640, 0o604, 0o644, 0o660, 0o666, 0o610, 0o601] {
        fs::set_permissions(site.key(), fs::Permissions::from_mode(mode)).unwrap();
        let out = site.run(&["serve"]);
        let err = stderr_text(&out);
        assert_eq!(out.status.code(), Some(2), "{mode:o}: {err}");
        assert!(
            err.contains(site.key().to_str().unwrap()),
            "{mode:o}: {err}"
        );
        assert!(err.contains("TLS key file"), "{mode:o}: {err}");
        assert!(err.contains("group or other access"), "{mode:o}: {err}");
        assert!(!err.contains("BEGIN"), "{mode:o}: {err}");
        for line in leaf.key.lines().filter(|l| l.len() > 20) {
            assert!(
                !err.contains(line),
                "{mode:o}: the key content is in the error"
            );
        }
        // Nothing was started: the port is still free.
        assert!(std::net::TcpListener::bind(("127.0.0.1", site.port)).is_ok());
    }
}

/// Every other unusable pair is exit 2 too, naming the file: a missing key, a missing
/// certificate, a symlink, a certificate that is not one, a key that is not the certificate's.
#[test]
fn every_unusable_certificate_or_key_refuses_to_start_naming_the_file() {
    let site = Site::new();
    let other = site.pki.leaf();
    let refuse = |what: &str, named: &Path| {
        let out = site.run(&["serve"]);
        let err = stderr_text(&out);
        assert_eq!(out.status.code(), Some(2), "{what}: {err}");
        assert!(err.contains(named.to_str().unwrap()), "{what}: {err}");
    };
    // The key is not the certificate's.
    write_file(&site.key(), &other.key, 0o600);
    refuse("mismatch", &site.key());
    site.install(&other);
    // The certificate is not a certificate.
    write_file(&site.cert(), "not a certificate\n", 0o644);
    refuse("garbage certificate", &site.cert());
    site.install(&other);
    // A symlink in place of the certificate.
    let real = site.dir.path().join("tls/real.pem");
    fs::rename(site.cert(), &real).unwrap();
    symlink(&real, site.cert()).unwrap();
    refuse("symlink certificate", &site.cert());
    fs::remove_file(site.cert()).unwrap();
    // Missing files.
    refuse("missing certificate", &site.cert());
    fs::rename(&real, site.cert()).unwrap();
    fs::remove_file(site.key()).unwrap();
    refuse("missing key", &site.key());
}

/// HTTPS answers, plain HTTP on the TLS port gets no plain-text answer, SIGHUP reloads without
/// ending the process (its default action) and the service keeps answering, and SIGTERM stops it
/// with exit 0.
#[test]
fn serve_terminates_tls_survives_sighup_and_stops_on_sigterm() {
    let site = Site::new();
    let mut service = site.serve();
    let child = service.child();
    let mut log = Log::of(child);
    site.wait_up(service.child());

    let mut plain = TcpStream::connect(("127.0.0.1", site.port)).unwrap();
    plain.set_read_timeout(Some(GUARD)).unwrap();
    plain
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut said = Vec::new();
    let _ = plain.read_to_end(&mut said);
    assert!(
        !String::from_utf8_lossy(&said).contains("HTTP/"),
        "{said:?}"
    );

    // A renewal: the new pair is in place, then SIGHUP. The client trusts the CA both leaves chain to.
    site.install(&site.pki.leaf());
    signal(service.child(), Signal::HUP);
    // The reload runs in the background: wait until it has said so (an `info` line).
    log.wait_for("TLS certificate and key reloaded");
    assert!(
        service.child().try_wait().unwrap().is_none(),
        "SIGHUP ended the process"
    );
    site.wait_up(service.child());

    signal(service.child(), Signal::TERM);
    let code = wait_exit(service.child(), Duration::from_secs(10));
    let err = log.rest();
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("BEGIN"), "{err}");
}

/// `wardenlens health` against a TLS `serve` (ADR 0016 4a): healthy with the certificate the
/// service serves; after a renewal the service has not picked up, it fails and says "pinned leaf
/// mismatch" (not a dead service); after SIGHUP it is healthy again; an unusable certificate file
/// fails it naming the file.
#[test]
fn health_pins_the_certificate_the_service_serves() {
    let site = Site::new();
    let mut service = site.serve();
    let mut log = Log::of(service.child());
    site.wait_up(service.child());

    let out = site.run(&["health"]);
    assert!(out.status.success(), "{}", stderr_text(&out));

    // Renewed on disk, not yet reloaded by the service.
    site.install(&site.pki.leaf());
    let out = site.run(&["health"]);
    let err = stderr_text(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("pinned leaf mismatch"), "{err}");
    assert!(!err.contains("BEGIN"), "{err}");

    signal(service.child(), Signal::HUP);
    log.wait_for("TLS certificate and key reloaded");
    let out = site.run(&["health"]);
    assert!(out.status.success(), "{}", stderr_text(&out));

    // A certificate file the loader refuses: the probe fails and names it.
    let real = site.dir.path().join("tls/real.pem");
    fs::rename(site.cert(), &real).unwrap();
    symlink(&real, site.cert()).unwrap();
    let out = site.run(&["health"]);
    let err = stderr_text(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains(site.cert().to_str().unwrap()), "{err}");

    signal(service.child(), Signal::TERM);
    assert_eq!(wait_exit(service.child(), Duration::from_secs(10)), 0);
}
