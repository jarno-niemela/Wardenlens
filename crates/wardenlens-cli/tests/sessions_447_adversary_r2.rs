//! #447 adversary round 2: the stand-in log fix, the admission 503s and the canonical origins,
//! through the real binary and accept loop. Synthetic temporary sites only, environment cleared,
//! loopback only.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "test code: helpers outside #[test] fns, a panic is a failure, small synthetic durations, end-to-end scenarios read top to bottom"
)]

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;
use wardenlens_index::Index;

const USER: &str = "alice";
const PW: &str = "synthetic horse battery";

struct Site {
    dir: TempDir,
    addr: SocketAddr,
}

impl Site {
    /// A site listening on `host` (`127.0.0.1` or `[::1]`) with extra `[api]` lines and extra
    /// sections; `None` when `host` cannot be bound here.
    fn with(host: &str, api_extra: &str, extra: &str) -> Option<Self> {
        let addr = {
            let l = std::net::TcpListener::bind(format!("{host}:0")).ok()?;
            l.local_addr().unwrap()
        };
        let dir = tempfile::tempdir().unwrap();
        for d in [".", "state", "keys", "hot", "archive"] {
            let p = dir.path().join(d);
            fs::create_dir_all(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let site = Self { dir, addr };
        let t = site.dir.path().display();
        let text = format!(
            "[api]\nlisten = \"{addr}\"\n{api_extra}\n[storage]\nhot_root = \"{t}/hot\"\n\
             archive_root = \"{t}/archive\"\n[database]\npath = \"{t}/state/index.db\"\n\
             [secrets]\nkey_file = \"{t}/keys/secrets.key\"\n{extra}\n"
        );
        fs::write(site.config(), text).unwrap();
        fs::set_permissions(site.config(), fs::Permissions::from_mode(0o600)).unwrap();
        let init = site.run(&["secrets", "init"], b"");
        assert!(init.status.success(), "{}", text_of(&init.stderr));
        let add = site.run(
            &["user", "add", USER, "--role", "admin"],
            format!("{PW}\n").as_bytes(),
        );
        assert!(add.status.success(), "{}", text_of(&add.stderr));
        Some(site)
    }

    fn new() -> Self {
        Self::with("127.0.0.1", "", "").unwrap()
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

    fn run(&self, args: &[&str], stdin: &[u8]) -> Output {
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

    /// Starts `serve` and waits until `health` answers.
    fn serve(&self) -> Service {
        let mut child = self
            .command(&["serve"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(child.try_wait().unwrap().is_none(), "serve exited early");
            if try_raw(
                self.addr,
                "GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            )
            .is_some_and(|r| r.status == 200)
            {
                break;
            }
            assert!(Instant::now() < end, "the API did not come up");
            std::thread::sleep(Duration::from_millis(50));
        }
        Service {
            child: Some(child),
            addr: self.addr,
        }
    }

    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }
}

struct Service {
    child: Option<Child>,
    addr: SocketAddr,
}

impl Service {
    /// SIGTERM, wait, and return the whole stderr.
    fn stop(mut self) -> String {
        let mut child = self.child.take().unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        kill_process(pid, Signal::TERM).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > end {
                child.kill().unwrap();
                panic!("serve did not stop");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut s = String::new();
        child.stderr.take().unwrap().read_to_string(&mut s).unwrap();
        s
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn text_of(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[derive(Debug)]
struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn headers(&self, name: &str) -> Vec<String> {
        let prefix = format!("{}:", name.to_ascii_lowercase());
        self.head
            .lines()
            .filter(|l| l.to_ascii_lowercase().starts_with(&prefix))
            .map(|l| l.get(prefix.len()..).unwrap_or("").trim().to_owned())
            .collect()
    }
}

/// Raw bytes on one connection; the first reply. `None` when the connection failed.
fn try_raw(addr: SocketAddr, req: &str) -> Option<Reply> {
    try_raw_bytes(addr, req.as_bytes())
}

fn try_raw_bytes(addr: SocketAddr, req: &[u8]) -> Option<Reply> {
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(req).ok()?;
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = text_of(&buf);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Some(Reply {
        status: head.split(' ').nth(1)?.parse().ok()?,
        head: head.to_owned(),
        body: body.to_owned(),
    })
}

fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n").into_bytes();
    for (k, v) in headers {
        req.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    if !body.is_empty() {
        req.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    req.extend_from_slice(b"\r\n");
    req.extend_from_slice(body);
    try_raw_bytes(addr, &req).unwrap_or_else(|| panic!("no reply to {method} {path}"))
}

fn login_body() -> String {
    serde_json::json!({"username": USER, "password": PW}).to_string()
}

fn login_with_origin(addr: SocketAddr, origin: &str) -> Reply {
    request(
        addr,
        "POST",
        "/api/v1/session",
        &[("Origin", origin), ("Content-Type", "application/json")],
        login_body().as_bytes(),
    )
}

/// A login head with a declared body that never comes: admission (one login per peer key) is
/// taken before the body is read, so the connection holds the loopback key until the 2 s body
/// deadline.
fn hold_login_key(addr: SocketAddr, origin: &str) -> TcpStream {
    let mut s = TcpStream::connect(addr).unwrap();
    let head = format!(
        "POST /api/v1/session HTTP/1.1\r\nHost: {addr}\r\nOrigin: {origin}\r\n\
         Content-Type: application/json\r\nContent-Length: 60\r\n\r\n"
    );
    s.write_all(head.as_bytes()).unwrap();
    s
}

/// The round-1 major's class (an unauthenticated client grows the log by one `ERROR` line per
/// request) on the healthy service: a second login from a peer key that already has one in
/// flight is `503` (`KeyBusy`), unmarked, so the trace layer logs `ERROR` for every one. The
/// login's own refusal log is deliberately sampled (`sample_refusal`); the trace line is not.
#[test]
#[ignore = "#474: admission and capacity 503s still log ERROR per request"]
fn login_admission_refusals_do_not_log_an_error_per_request() {
    let site = Site::new();
    let svc = site.serve();
    let o = site.origin();
    let mut refused = 0;
    let end = Instant::now() + Duration::from_secs(60);
    let mut holder = Some(hold_login_key(svc.addr, &o));
    while refused < 6 {
        assert!(Instant::now() < end, "no admission refusal observed");
        let r = login_with_origin(svc.addr, &o);
        match r.status {
            503 => refused += 1,
            // The holder was not admitted yet, or its body deadline passed: hold again.
            200 | 408 => {
                drop(holder.take());
                holder = Some(hold_login_key(svc.addr, &o));
            }
            other => panic!("unexpected {other}: {}", r.head),
        }
    }
    drop(holder);
    let log = svc.stop();
    let errors: Vec<&str> = log.lines().filter(|l| l.contains(" ERROR ")).collect();
    assert!(
        errors.len() < refused,
        "{} ERROR lines for {refused} refused logins:\n{log}",
        errors.len()
    );
}

/// The stand-in 503 through the binary: no `Retry-After` on any method (HEAD included), on
/// keep-alive (several requests on one connection) as well as fresh connections, and still the
/// one start-up `ERROR` line in total.
#[test]
fn the_stand_in_has_no_retry_after_and_keep_alive_floods_add_no_error() {
    let site = Site::new();
    Index::open(&site.db())
        .unwrap()
        .plant_malformed_csrf_key()
        .unwrap();
    let svc = site.serve();
    for path in ["/api/v1/session", "/api/v1/me/preferences"] {
        for method in [
            "GET", "HEAD", "POST", "PUT", "DELETE", "OPTIONS", "TRACE", "FOO",
        ] {
            let r = request(svc.addr, method, path, &[], b"");
            assert_eq!(r.status, 503, "{method} {path}: {}", r.head);
            assert!(
                r.headers("retry-after").is_empty(),
                "{method} {path}: {}",
                r.head
            );
        }
    }
    // 20 requests pipelined on one keep-alive connection, the last one closing.
    let mut s = TcpStream::connect(svc.addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut batch = Vec::new();
    for i in 0..20 {
        let close = if i == 19 { "Connection: close\r\n" } else { "" };
        batch.extend_from_slice(
            format!("GET /api/v1/session HTTP/1.1\r\nHost: x\r\n{close}\r\n").as_bytes(),
        );
    }
    s.write_all(&batch).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = text_of(&buf);
    assert_eq!(text.matches("HTTP/1.1 503").count(), 20, "{text}");
    let log = svc.stop();
    let errors: Vec<&str> = log.lines().filter(|l| l.contains(" ERROR ")).collect();
    assert_eq!(errors.len(), 1, "{log}");
    assert!(errors[0].contains("auth_keys_corrupt"), "{log}");
}

/// An IPv4-mapped loopback listener (`[::ffff:127.0.0.1]`): canonically loopback, so the config
/// accepts it plain, it implies the three loopback origins, and the mapped peer is loopback.
#[test]
fn a_mapped_loopback_listener_implies_the_loopback_origins() {
    let Some(site) = Site::with("[::ffff:127.0.0.1]", "", "") else {
        return;
    };
    let port = site.addr.port();
    let svc = site.serve();
    for origin in [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ] {
        let r = login_with_origin(svc.addr, &origin);
        assert_eq!(r.status, 200, "{origin}: {} {}", r.head, r.body);
    }
    for origin in [
        format!("https://127.0.0.1:{port}"),
        format!("http://[::ffff:127.0.0.1]:{port}"),
        format!("http://127.0.0.1:{}", port.wrapping_add(1)),
    ] {
        let r = login_with_origin(svc.addr, &origin);
        assert_eq!(r.status, 403, "{origin}: {}", r.head);
    }
    let log = svc.stop();
    assert!(!log.contains(" ERROR "), "{log}");
}
