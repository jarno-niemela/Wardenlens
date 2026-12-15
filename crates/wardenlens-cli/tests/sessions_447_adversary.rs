//! #447 adversary: the session routes of `wardenlens serve` through the real binary and its real
//! accept loop. Synthetic temporary sites only; the environment is cleared, so nothing of the
//! user's config, data or vault is read. Synthetic user name and password; loopback only.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::too_many_lines,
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

    fn token(&self) -> String {
        let out = self.run(&["token", "create", "--name", "t447"], b"");
        assert!(out.status.success(), "{}", text_of(&out.stderr));
        text_of(&out.stdout).trim().to_owned()
    }

    /// Starts `serve` and waits until `health` answers.
    fn serve(&self) -> Service {
        self.serve_when_up(|| {
            try_raw(
                self.addr,
                "GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            )
            .is_some_and(|r| r.status == 200)
        })
    }

    /// Starts `serve` and waits until `up` says it answers.
    fn serve_when_up(&self, up: impl Fn() -> bool) -> Service {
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
            if up() {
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

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }

    fn cookie_pair(&self) -> String {
        let set = self.headers("set-cookie");
        assert_eq!(set.len(), 1, "{}", self.head);
        set[0].split(';').next().unwrap().to_owned()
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

/// Login, bootstrap, logout through the binary; the cookie is the plain-loopback one, the
/// bootstrap matches the login, logout needs Origin and CSRF, and the cookie is then dead.
#[test]
fn login_bootstrap_and_logout_through_the_binary() {
    let site = Site::new();
    let svc = site.serve();
    let origin = site.origin();
    let ok = login_with_origin(svc.addr, &origin);
    assert_eq!(ok.status, 200, "{} {}", ok.head, ok.body);
    let cookie = ok.cookie_pair();
    assert!(cookie.starts_with("wl_session="), "{cookie}");
    let csrf = ok.json()["csrf_token"].as_str().unwrap().to_owned();
    assert_eq!(ok.json()["environment"], "production");

    let who = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &cookie)],
        b"",
    );
    assert_eq!(who.status, 200, "{}", who.head);
    assert_eq!(who.json()["csrf_token"], csrf.as_str());

    // A CSRF token for the right session but with the wrong Origin is refused.
    let wrong_origin = request(
        svc.addr,
        "DELETE",
        "/api/v1/session",
        &[
            ("Cookie", &cookie),
            ("Origin", "http://evil.example"),
            ("X-Wardenlens-Csrf", &csrf),
        ],
        b"",
    );
    assert_eq!(wrong_origin.status, 403, "{}", wrong_origin.head);
    // A cross-site fetch marker is refused even with the right Origin.
    let cross = request(
        svc.addr,
        "DELETE",
        "/api/v1/session",
        &[
            ("Cookie", &cookie),
            ("Origin", &origin),
            ("X-Wardenlens-Csrf", &csrf),
            ("Sec-Fetch-Site", "cross-site"),
        ],
        b"",
    );
    assert_eq!(cross.status, 403, "{}", cross.head);
    // A Referer on our origin is no substitute for a missing Origin.
    let referer_only = request(
        svc.addr,
        "DELETE",
        "/api/v1/session",
        &[
            ("Cookie", &cookie),
            ("Referer", &format!("{origin}/")),
            ("X-Wardenlens-Csrf", &csrf),
        ],
        b"",
    );
    assert_eq!(referer_only.status, 403, "{}", referer_only.head);
    // Still logged in after every refusal.
    let still = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &cookie)],
        b"",
    );
    assert_eq!(still.status, 200, "{}", still.head);

    let out = request(
        svc.addr,
        "DELETE",
        "/api/v1/session",
        &[
            ("Cookie", &cookie),
            ("Origin", &origin),
            ("X-Wardenlens-Csrf", &csrf),
        ],
        b"",
    );
    assert_eq!(out.status, 204, "{}", out.head);
    let after = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &cookie)],
        b"",
    );
    assert_eq!(after.status, 401, "{}", after.head);
    let log = svc.stop();
    assert!(!log.contains(PW), "the password reached the log");
    assert!(!log.contains(&csrf), "the CSRF token reached the log");
    let id = cookie.split('=').nth(1).unwrap();
    assert!(!log.contains(id), "the session id reached the log");
}

/// The Origin table through the binary (ADR 0009 section 4.2): the comparison is on scheme,
/// lowercased host and effective port; anything else in the value is refused.
#[test]
fn hostile_origins_through_the_binary() {
    let site = Site::new();
    let svc = site.serve();
    let port = svc.addr.port();
    let rows: Vec<(String, u16)> = vec![
        (format!("http://127.0.0.1:{port}"), 200),
        (format!("http://LOCALHOST:{port}"), 200),
        (format!("http://[0:0:0:0:0:0:0:1]:{port}"), 200),
        (format!("https://127.0.0.1:{port}"), 403),
        (format!("http://127.0.0.1:{port}/"), 403),
        (format!("http://127.0.0.1:{port}/x"), 403),
        (format!("http://127.0.0.1:{port}?a"), 403),
        (format!("http://user@127.0.0.1:{port}"), 403),
        (format!("http://127.1:{port}"), 403),
        (format!("http://localhost.:{port}"), 403),
        (format!("http://127.0.0.2:{port}"), 403),
        (format!("http://127.0.0.1:0{port}"), 403),
        (format!("http://127.0.0.1:{}", u32::from(port) + 65536), 403),
        (format!(" http://127.0.0.1:{port}"), 200), // leading OWS is stripped by HTTP itself
        (
            format!("http://127.0.0.1:{port}, http://127.0.0.1:{port}"),
            403,
        ),
        ("http://127.0.0.1".to_owned(), 403),
        ("null".to_owned(), 403),
        (String::new(), 403),
    ];
    for (origin, want) in rows {
        let r = login_with_origin(svc.addr, &origin);
        assert_eq!(r.status, want, "Origin {origin:?}: {}", r.head);
        if want != 200 {
            assert!(r.headers("set-cookie").is_empty(), "{origin:?}");
        }
    }
    // Two Origin fields, the first good: refused.
    let o = site.origin();
    let two = request(
        svc.addr,
        "POST",
        "/api/v1/session",
        &[
            ("Origin", &o),
            ("Origin", &o),
            ("Content-Type", "application/json"),
        ],
        login_body().as_bytes(),
    );
    assert_eq!(two.status, 403, "{}", two.head);
    // A Referer on our own origin does not replace a missing Origin.
    let referer = request(
        svc.addr,
        "POST",
        "/api/v1/session",
        &[
            ("Referer", &format!("{o}/login")),
            ("Content-Type", "application/json"),
        ],
        login_body().as_bytes(),
    );
    assert_eq!(referer.status, 403, "{}", referer.head);
    drop(svc.stop());
}

/// Hostile login bodies and heads through the real loop: each is refused without a cookie, none
/// takes the service down, and a correct login still works afterwards.
#[test]
fn hostile_login_requests_never_set_a_cookie_and_never_take_the_service_down() {
    let site = Site::new();
    let svc = site.serve();
    let o = site.origin();
    let ct = ("Content-Type", "application/json");
    let bodies: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"{".to_vec(),
        b"null".to_vec(),
        b"[]".to_vec(),
        br#"{"username":"alice"}"#.to_vec(),
        br#"{"username":"alice","password":5}"#.to_vec(),
        br#"{"username":"alice","password":"x","password":"synthetic horse battery"}"#.to_vec(),
        br#"{"username":"alice","password":"synthetic horse battery","extra":1}"#.to_vec(),
        br#"{"username":"ALICE\u0000","password":"synthetic horse battery"}"#.to_vec(),
        br#"{"username":"alice ","password":"synthetic horse battery"}"#.to_vec(),
        format!(
            r#"{{"username":"al{}ce","password":"synthetic horse battery"}}"#,
            char::from_u32(0x131).unwrap()
        )
        .into_bytes(),
        b"{\"username\":\"alice\",\"password\":\"\xff\xfe\"}".to_vec(),
        format!(r#"{{"username":"alice","password":"{}"}}"#, "p".repeat(257)).into_bytes(),
        format!(r#"{{"username":"{}","password":"x"}}"#, "a".repeat(5000)).into_bytes(),
    ];
    for body in &bodies {
        let r = request(
            svc.addr,
            "POST",
            "/api/v1/session",
            &[("Origin", &o), ct],
            body,
        );
        assert!(
            (400..500).contains(&r.status),
            "{:?}: {} {}",
            text_of(body),
            r.head,
            r.body
        );
        assert!(r.headers("set-cookie").is_empty(), "{:?}", text_of(body));
    }
    // Head-level hostility: no Content-Length (chunked), a lying Content-Length, a wrong type.
    let good = login_body();
    let chunked = format!(
        "POST /api/v1/session HTTP/1.1\r\nHost: x\r\nOrigin: {o}\r\nContent-Type: application/json\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{good}\r\n0\r\n\r\n",
        good.len()
    );
    let r = try_raw(svc.addr, &chunked).unwrap();
    assert!(r.headers("set-cookie").is_empty(), "chunked: {}", r.head);
    let short = format!(
        "POST /api/v1/session HTTP/1.1\r\nHost: x\r\nOrigin: {o}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{good}",
        good.len() - 1
    );
    let r = try_raw(svc.addr, &short).unwrap();
    assert!(r.headers("set-cookie").is_empty(), "short: {}", r.head);
    let r = request(
        svc.addr,
        "POST",
        "/api/v1/session",
        &[("Origin", &o), ("Content-Type", "text/plain")],
        good.as_bytes(),
    );
    assert_eq!(r.status, 415, "{}", r.head);
    let r = request(
        svc.addr,
        "POST",
        "/api/v1/session",
        &[
            ("Origin", &o),
            ("Content-Type", "application/json"),
            ("Content-Length", "999999999"),
        ],
        b"",
    );
    assert!(r.status == 413 || r.status == 400, "{}", r.head);

    // A Cookie header of hostile shape on the bootstrap: 401, no clearing cookie.
    for cookie in [
        "wl_session=",
        "wl_session=a; wl_session=b",
        &format!("wl_session={}", "A".repeat(5000)),
        "wl_session=\u{00e9}",
    ] {
        let r = request(
            svc.addr,
            "GET",
            "/api/v1/session",
            &[("Cookie", cookie)],
            b"",
        );
        assert!(r.status == 401 || r.status == 400, "{cookie:?}: {}", r.head);
        assert!(r.headers("set-cookie").is_empty(), "{cookie:?}");
    }
    // A well-formed id that names no session is a 401 (with the clearing cookie of section 3.6).
    let unknown = format!("wl_session={}", "A".repeat(43));
    let r = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &unknown)],
        b"",
    );
    assert_eq!(r.status, 401, "{}", r.head);

    let ok = login_with_origin(svc.addr, &o);
    assert_eq!(
        ok.status, 200,
        "the service survived: {} {}",
        ok.head, ok.body
    );
    drop(svc.stop());
}

/// A corrupt `auth_keys` row through the binary: every method on both cookie routes is 503 with no
/// cookie, the token API and health work, and the log has exactly one error line, however many
/// requests were refused.
#[test]
fn a_corrupt_key_through_the_binary_is_503_only_on_the_cookie_routes_and_one_log_line() {
    let site = Site::new();
    Index::open(&site.db())
        .unwrap()
        .plant_malformed_csrf_key()
        .unwrap();
    let token = site.token();
    let svc = site.serve();
    let o = site.origin();
    for path in [
        "/api/v1/session",
        "/api/v1/me/preferences",
        "/api/v1/session?x=1",
    ] {
        for method in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
            let r = request(
                svc.addr,
                method,
                path,
                &[("Origin", &o), ("Content-Type", "application/json")],
                login_body().as_bytes(),
            );
            assert_eq!(r.status, 503, "{method} {path}: {}", r.head);
            assert!(r.headers("set-cookie").is_empty(), "{method} {path}");
        }
    }
    let bearer = format!("Bearer {token}");
    let storage = request(
        svc.addr,
        "GET",
        "/api/v1/storage",
        &[("Authorization", &bearer)],
        b"",
    );
    assert_eq!(storage.status, 200, "{}", storage.head);
    let unauth = request(svc.addr, "GET", "/api/v1/storage", &[], b"");
    assert_eq!(unauth.status, 401, "{}", unauth.head);
    let log = svc.stop();
    let ours: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("ERROR") && l.contains("auth_keys"))
        .collect();
    assert_eq!(ours.len(), 1, "{log}");
    assert!(ours[0].contains("auth_keys_corrupt"), "{log}");
    // The planted row is still there: the service never "repaired" it by replacing the key.
    assert!(
        Index::open(&site.db()).unwrap().csrf_key().is_err(),
        "the corrupt row was rewritten"
    );
}

/// The key created on the first start is the stored one, and it is stable across restarts: the
/// CSRF token of a session is the same after a restart, and the stored key did not change.
#[test]
fn the_first_start_key_is_stored_once_and_survives_restarts() {
    let site = Site::new();
    assert!(
        Index::open(&site.db())
            .unwrap()
            .csrf_key()
            .unwrap()
            .is_none(),
        "no key before the first start"
    );
    let svc = site.serve();
    let ok = login_with_origin(svc.addr, &site.origin());
    assert_eq!(ok.status, 200, "{}", ok.head);
    let cookie = ok.cookie_pair();
    let csrf = ok.json()["csrf_token"].as_str().unwrap().to_owned();
    let log = svc.stop();
    assert!(!log.contains("ERROR"), "{log}");
    let key1 = Index::open(&site.db())
        .unwrap()
        .csrf_key()
        .unwrap()
        .unwrap();
    for _ in 0..2 {
        let svc = site.serve();
        let who = request(
            svc.addr,
            "GET",
            "/api/v1/session",
            &[("Cookie", &cookie)],
            b"",
        );
        assert_eq!(who.status, 200, "{}", who.head);
        assert_eq!(who.json()["csrf_token"], csrf.as_str());
        drop(svc.stop());
    }
    let key2 = Index::open(&site.db())
        .unwrap()
        .csrf_key()
        .unwrap()
        .unwrap();
    assert_eq!(key1.as_bytes(), key2.as_bytes());
}

/// Two `serve` processes started together on a fresh index: one is refused, and the survivor's
/// key is the stored key (its token survives a restart).
#[test]
fn two_simultaneous_first_starts_agree_on_one_key() {
    let site = Site::new();
    let mut a = site
        .command(&["serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut b = site
        .command(&["serve"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // One of them exits (refused by the instance lock); wait for it.
    let end = Instant::now() + Duration::from_secs(30);
    let survivor = loop {
        if let Some(st) = a.try_wait().unwrap() {
            assert_eq!(st.code(), Some(2));
            break b;
        }
        if let Some(st) = b.try_wait().unwrap() {
            assert_eq!(st.code(), Some(2));
            break a;
        }
        assert!(Instant::now() < end, "neither instance was refused");
        std::thread::sleep(Duration::from_millis(20));
    };
    // Wait for the survivor's API.
    let end = Instant::now() + Duration::from_secs(30);
    while try_raw(
        site.addr,
        "GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .is_none_or(|r| r.status != 200)
    {
        assert!(Instant::now() < end, "the survivor did not come up");
        std::thread::sleep(Duration::from_millis(50));
    }
    let svc = Service {
        child: Some(survivor),
        addr: site.addr,
    };
    let ok = login_with_origin(svc.addr, &site.origin());
    assert_eq!(ok.status, 200, "{}", ok.head);
    let (cookie, csrf) = (
        ok.cookie_pair(),
        ok.json()["csrf_token"].as_str().unwrap().to_owned(),
    );
    drop(svc.stop());
    let svc = site.serve();
    let who = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &cookie)],
        b"",
    );
    assert_eq!(who.status, 200, "{}", who.head);
    assert_eq!(who.json()["csrf_token"], csrf.as_str());
    drop(svc.stop());
}

/// An IPv6 loopback listener: the peer `::1` is loopback, so a plain login is allowed, and the
/// three loopback origins at the bound port are allowed.
#[test]
fn an_ipv6_loopback_listener_allows_the_loopback_origins_and_the_peer() {
    let Some(site) = Site::with("[::1]", "", "") else {
        return; // no IPv6 loopback on this host
    };
    let svc = site.serve();
    let port = svc.addr.port();
    for origin in [
        format!("http://[::1]:{port}"),
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
    ] {
        let r = login_with_origin(svc.addr, &origin);
        assert_eq!(r.status, 200, "{origin}: {}", r.head);
    }
    drop(svc.stop());
}

/// `service.environment = "staging"` and an https proxy origin reach the cookie: the staging,
/// secure name, and the proxy origin may log in from a loopback peer.
#[test]
fn staging_and_a_proxy_origin_reach_the_cookie() {
    let site = Site::with(
        "127.0.0.1",
        "allowed_origins = [\"https://nvr.example\"]",
        "[service]\nenvironment = \"staging\"",
    )
    .unwrap();
    let svc = site.serve();
    let r = login_with_origin(svc.addr, "https://nvr.example");
    assert_eq!(r.status, 200, "{} {}", r.head, r.body);
    let set = &r.headers("set-cookie")[0];
    assert!(set.starts_with("__Host-wl_staging_session="), "{set}");
    assert!(set.contains("Secure"), "{set}");
    assert_eq!(r.json()["environment"], "staging");
    // The proxy's origin on another scheme or port is not the same origin.
    for other in [
        "http://nvr.example",
        "https://nvr.example:8443",
        "https://NVR.example.",
    ] {
        let r = login_with_origin(svc.addr, other);
        assert_eq!(r.status, 403, "{other}: {}", r.head);
    }
    drop(svc.stop());
}

/// #447 acceptance criterion: "A missing or corrupt `auth_keys` row logs one error". Through the
/// binary, every request any unauthenticated client sends to a stand-in route adds an `ERROR` line
/// (the API's 5xx trace), so the one error becomes one per request, without bound.
#[test]
fn a_corrupt_key_logs_one_error_however_many_requests_are_refused() {
    let site = Site::new();
    Index::open(&site.db())
        .unwrap()
        .plant_malformed_csrf_key()
        .unwrap();
    let svc = site.serve();
    // What an open UI tab does: fetch the bootstrap, a few times. No credential at all.
    for _ in 0..5 {
        let r = request(svc.addr, "GET", "/api/v1/session", &[], b"");
        assert_eq!(r.status, 503, "{}", r.head);
    }
    let log = svc.stop();
    let errors: Vec<&str> = log.lines().filter(|l| l.contains(" ERROR ")).collect();
    assert_eq!(errors.len(), 1, "{log}");
}

fn sha_hex(data: &[u8]) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in sha2::Sha256::digest(data) {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Writes a three-file bundle (index, js, css; manifest order js then css) under `dir` and returns
/// the ADR 0010 section 9 id computed here from the ADR text.
fn write_bundle(dir: &std::path::Path) -> String {
    let index: &[u8] = b"<!doctype html><title>synthetic</title>";
    let js: &[u8] = b"console.log('synthetic');";
    let css: &[u8] = b"body{}";
    let jn = format!("app-{}.js", sha_hex(js).get(..16).unwrap());
    let cn = format!("style-{}.css", sha_hex(css).get(..16).unwrap());
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("index.html"), index).unwrap();
    fs::write(dir.join(&jn), js).unwrap();
    fs::write(dir.join(&cn), css).unwrap();
    let entry =
        |n: &str, d: &[u8]| serde_json::json!({"name": n, "size": d.len(), "sha256": sha_hex(d)});
    let manifest = serde_json::json!({
        "schema": 1, "index": "index.html", "openapi_sha256": "0".repeat(64),
        "files": [entry(&jn, js), entry("index.html", index), entry(&cn, css)]
    });
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let lines = format!("{jn} {}\n{cn} {}\n", sha_hex(js), sha_hex(css));
    sha_hex(lines.as_bytes()).get(..16).unwrap().to_owned()
}

/// The bootstrap's `ui_bundle` through the binary is exactly the ADR's id of the bundle on disk,
/// on the login and on the bootstrap, and stays the same across a restart.
#[test]
fn the_bootstrap_carries_the_adr_bundle_id_of_the_loaded_bundle() {
    let probe = tempfile::tempdir().unwrap();
    let ui_dir = probe.path().join("ui");
    let want = write_bundle(&ui_dir);
    let site = Site::with(
        "127.0.0.1",
        "",
        &format!("[ui]\nassets_dir = \"{}\"", ui_dir.display()),
    )
    .unwrap();
    for _ in 0..2 {
        let svc = site.serve();
        let root = request(svc.addr, "GET", "/", &[], b"");
        assert_eq!(root.status, 200, "{}", root.head);
        let ok = login_with_origin(svc.addr, &site.origin());
        assert_eq!(ok.status, 200, "{} {}", ok.head, ok.body);
        assert_eq!(ok.json()["ui_bundle"], want.as_str(), "{}", ok.body);
        let cookie = ok.cookie_pair();
        let who = request(
            svc.addr,
            "GET",
            "/api/v1/session",
            &[("Cookie", &cookie)],
            b"",
        );
        assert_eq!(who.json()["ui_bundle"], want.as_str(), "{}", who.body);
        drop(svc.stop());
    }
}

/// With a corrupt key the UI is still served (only the cookie routes are refused).
#[test]
fn a_corrupt_key_still_serves_the_ui() {
    let probe = tempfile::tempdir().unwrap();
    let ui_dir = probe.path().join("ui");
    let _ = write_bundle(&ui_dir);
    let site = Site::with(
        "127.0.0.1",
        "",
        &format!("[ui]\nassets_dir = \"{}\"", ui_dir.display()),
    )
    .unwrap();
    Index::open(&site.db())
        .unwrap()
        .plant_malformed_csrf_key()
        .unwrap();
    let svc = site.serve();
    for path in ["/", "/cameras/x", "/api/v1/health"] {
        let r = request(svc.addr, "GET", path, &[], b"");
        assert_eq!(r.status, 200, "{path}: {}", r.head);
    }
    let r = request(svc.addr, "GET", "/api/v1/session", &[], b"");
    assert_eq!(r.status, 503, "{}", r.head);
    drop(svc.stop());
}

/// A dual-stack wildcard listener (`[::]`, TLS configured, so served over TLS since #295): an
/// IPv4 loopback client arrives as `::ffff:127.0.0.1`; a wildcard implies no origin, so only the
/// configured one may log in. (Before #295 the listener was plain and the login had to
/// canonicalise that peer to loopback to pass the plain-HTTP rule; over TLS that rule is not in
/// play, and the TLS-but-plain warning is gone.)
#[test]
fn a_dual_stack_wildcard_tls_listener_logs_in_only_from_the_configured_origin() {
    let probe = std::net::TcpListener::bind("[::]:0");
    let Ok(probe) = probe else { return };
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let Some(mut site) = Site::with("127.0.0.1", "", "") else {
        return;
    };
    let t = site.dir.path().display().to_string();
    let text = format!(
        "[api]\nlisten = \"[::]:{port}\"\nallow_unspecified_bind = true\n\
         tls_cert_file = \"{t}/keys/c.pem\"\ntls_key_file = \"{t}/keys/k.pem\"\n\
         allowed_origins = [\"https://nvr.example\"]\n[storage]\nhot_root = \"{t}/hot\"\n\
         archive_root = \"{t}/archive\"\n[database]\npath = \"{t}/state/index.db\"\n\
         [secrets]\nkey_file = \"{t}/keys/secrets.key\"\n"
    );
    fs::write(site.config(), text).unwrap();
    site.addr = format!("127.0.0.1:{port}").parse().unwrap();
    let ca = write_tls_pair(&site.dir.path().join("keys"));
    let up = || {
        tls_raw(
            site.addr,
            &ca,
            b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .is_some_and(|r| r.status == 200)
    };
    let svc = site.serve_when_up(up);
    let login = |origin: &str| {
        let body = login_body();
        let req = format!(
            "POST /api/v1/session HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nOrigin: {origin}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            svc.addr,
            body.len()
        );
        tls_raw(svc.addr, &ca, req.as_bytes()).unwrap()
    };
    let ok = login("https://nvr.example");
    assert_eq!(ok.status, 200, "{} {}", ok.head, ok.body);
    assert!(ok.cookie_pair().starts_with("__Host-wl_session="));
    for origin in [
        format!("http://127.0.0.1:{port}"),
        format!("https://127.0.0.1:{port}"),
        format!("http://[::]:{port}"),
        format!("https://[::]:{port}"),
    ] {
        let r = login(&origin);
        assert_eq!(r.status, 403, "{origin}: {}", r.head);
    }
    let log = svc.stop();
    assert!(
        !log.contains("plain HTTP"),
        "the listener terminates TLS, so no TLS-but-plain warning: {log}"
    );
}

/// A synthetic CA and a certificate for `127.0.0.1` and `nvr.example` written to `dir` as
/// `c.pem` (0644) and `k.pem` (0600); the CA's PEM.
fn write_tls_pair(dir: &std::path::Path) -> String {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    use std::os::unix::fs::OpenOptionsExt;
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_pem = ca_params.self_signed(&ca_key).unwrap().pem();
    let issuer = Issuer::new(ca_params, ca_key);
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["127.0.0.1".to_owned(), "nvr.example".to_owned()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    for (name, text, mode) in [
        ("c.pem", cert.pem(), 0o644),
        ("k.pem", key.serialize_pem(), 0o600),
    ] {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(dir.join(name))
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }
    ca_pem
}

/// Raw bytes over TLS (HTTP/1.1 only) on one connection; the first reply. `None` when the
/// connection or the handshake failed.
fn tls_raw(addr: SocketAddr, ca_pem: &str, req: &[u8]) -> Option<Reply> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let tcp = tokio::net::TcpStream::connect(addr).await.ok()?;
        let client =
            wardenlens_tls::testing::TestClient::hybrid_first(ca_pem.as_bytes(), "127.0.0.1")
                .unwrap()
                .with_alpn(&[b"http/1.1"]);
        let mut tls = client.connect(tcp).await.ok()?;
        tls.write_all(req).await.ok()?;
        let mut buf = Vec::new();
        let _ = tls.read_to_end(&mut buf).await;
        let text = text_of(&buf);
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        Some(Reply {
            status: head.split(' ').nth(1)?.parse().ok()?,
            head: head.to_owned(),
            body: body.to_owned(),
        })
    })
}
