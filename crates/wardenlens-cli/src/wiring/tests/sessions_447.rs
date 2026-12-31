//! The session routes through the real accept loop (#447): login, the session bootstrap, logout,
//! the peer address that reaches the login, the token API beside them, and the `503` of a service
//! whose CSRF key cannot be loaded. Synthetic user, TEST-NET-free: everything is on loopback.

use super::ui::tests::{Capture, bundle};
use super::*;
use std::fmt::Write as _;
use wardenlens_core::auth_store::NewUser;
use wardenlens_core::user::{PasswordHash, Role, Username};
use wardenlens_core::user_change::{Actor, LastAdmin, PasswordOrigin, UserChange, UserRef};

/// The command line with `--force`: these tests are not about the last admin.
const HOST: Actor = Actor::CommandLine(LastAdmin::MayGo);

/// Serialises the tests that read the log (see `ui_289::LOGS`).
static LOGS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) const PASSWORD: &str = "synthetic-pass-12";
/// The Argon2id hash of [`PASSWORD`] at the current cost (m=64 MiB, t=3, p=1), salt of seven bytes.
const PHC: &str = "$argon2id$v=19$m=65536,t=3,p=1$BwcHBwcHBwcHBwcHBwcHBw$C8a9U7dUMjWJSgCT2jkM0bCjecMhqTa0YLU4Spo/eWI";

/// Adds the synthetic admin `alice` to the site's index (the service is not running).
fn add_alice(site: &Site) {
    add_user(site, "alice", Role::Admin);
}

/// Adds a synthetic user with [`PASSWORD`] to the site's index.
pub(super) fn add_user(site: &Site, name: &str, role: Role) {
    let mut index = Index::open(site.config.database_path()).unwrap();
    index
        .add_user(
            &HOST,
            &NewUser {
                name: Username::parse(name).unwrap(),
                role,
                password_hash: PasswordHash::new(PHC).unwrap(),
                now: UnixMs::new(1_700_000_000_000).unwrap(),
                password_origin: PasswordOrigin::Chosen,
            },
        )
        .unwrap();
}

pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) head: String,
    pub(super) body: String,
}

impl Reply {
    /// Every value of the header `name` (case-insensitive).
    fn headers(&self, name: &str) -> Vec<String> {
        let prefix = format!("{}:", name.to_ascii_lowercase());
        self.head
            .lines()
            .filter(|l| l.to_ascii_lowercase().starts_with(&prefix))
            .map(|l| l[prefix.len()..].trim().to_owned())
            .collect()
    }

    pub(super) fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

/// One request on its own connection; `headers` are written as given.
pub(super) async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Reply {
    let mut s = TcpStream::connect(addr).await.unwrap();
    exchange(&mut s, method, path, headers, body, false).await
}

/// One request on `s`, then the reply up to the close. `tls`: a TLS stream closed without a
/// `close_notify` ends the read with an error, and what was read is the reply; on a plain stream
/// a read error is a failure.
async fn exchange<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
    tls: bool,
) -> Reply {
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (k, v) in headers {
        let _ = write!(req, "{k}: {v}\r\n");
    }
    if !body.is_empty() {
        let _ = write!(req, "Content-Length: {}\r\n", body.len());
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let read = s.read_to_end(&mut buf).await;
    if !tls {
        read.unwrap();
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Reply {
        status: head.split(' ').nth(1).unwrap().parse().unwrap(),
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

pub(super) async fn login(addr: SocketAddr, user: &str, password: &str) -> Reply {
    let origin = format!("http://{addr}");
    let body = serde_json::json!({"username": user, "password": password}).to_string();
    request(
        addr,
        "POST",
        "/api/v1/session",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        &body,
    )
    .await
}

/// The `name=value` pair of the cookie a reply sets.
pub(super) fn cookie_pair(r: &Reply) -> String {
    let set = r.headers("set-cookie");
    assert_eq!(set.len(), 1, "{:?}", r.head);
    set[0].split(';').next().unwrap().to_owned()
}

/// Login sets the cookie, the cookie opens `GET /api/v1/session`, logout clears it, and the old
/// cookie is then a 401; the token API answers beside it and still needs its token.
#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario, read top to bottom"
)]
async fn login_session_and_logout_through_the_real_accept_loop() {
    let site = Site::new();
    add_alice(&site);
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let origin = format!("http://{}", svc.addr);

    // A wrong password and an unknown user are the same 401 and set no cookie.
    let bad = login(svc.addr, "alice", "wrong-password-1").await;
    assert_eq!(bad.status, 401, "{}", bad.head);
    assert_eq!(bad.headers("set-cookie").len(), 0);

    let ok = login(svc.addr, "alice", PASSWORD).await;
    assert_eq!(ok.status, 200, "{} {}", ok.head, ok.body);
    let cookie = cookie_pair(&ok);
    assert!(
        cookie.starts_with("wl_session="),
        "plain loopback: {cookie}"
    );
    let set = &ok.headers("set-cookie")[0];
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Strict"),
        "{set}"
    );
    assert!(
        !set.contains("Secure"),
        "a plain loopback origin is not secure: {set}"
    );
    let boot = ok.json();
    assert_eq!(boot["user"]["name"], "alice");
    assert_eq!(boot["environment"], "production");
    assert!(boot["ui_bundle"].is_null(), "no UI bundle is loaded");
    let csrf = boot["csrf_token"].as_str().unwrap().to_owned();
    assert_eq!(csrf.len(), 43);

    let who = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(who.status, 200, "{} {}", who.head, who.body);
    assert_eq!(who.json()["user"]["name"], "alice");
    assert_eq!(
        who.json()["csrf_token"],
        csrf,
        "the token is derived, so it is stable"
    );

    // Logout needs the Origin and the CSRF header, like every unsafe cookie request.
    let no_csrf = request(
        svc.addr,
        "DELETE",
        "/api/v1/session",
        &[("Cookie", &cookie), ("Origin", &origin)],
        "",
    )
    .await;
    assert_eq!(no_csrf.status, 403, "{}", no_csrf.head);
    let out = request(
        svc.addr,
        "DELETE",
        "/api/v1/session",
        &[
            ("Cookie", &cookie),
            ("Origin", &origin),
            ("X-Wardenlens-Csrf", &csrf),
        ],
        "",
    )
    .await;
    assert_eq!(out.status, 204, "{}", out.head);
    let cleared = &out.headers("set-cookie")[0];
    assert!(
        cleared.starts_with("wl_session=;") && cleared.contains("Max-Age=0"),
        "{cleared}"
    );

    let after = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(after.status, 401, "{}", after.head);

    // The token API beside it: no token is 401, the token is 200, and the cookie is no token.
    assert_eq!(
        request(svc.addr, "GET", "/api/v1/storage", &[], "")
            .await
            .status,
        401
    );
    assert_eq!(svc.get("/api/v1/storage").await.0, 200);
    let by_cookie = request(
        svc.addr,
        "GET",
        "/api/v1/storage",
        &[("Cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(by_cookie.status, 401);
    svc.shutdown().await.1.unwrap();
}

/// The key is created on the first start and is the same on the next one: a token minted by the
/// first run is valid in the second (so the first run's session also still opens).
#[tokio::test(flavor = "multi_thread")]
async fn the_csrf_key_survives_a_restart_and_so_does_the_session() {
    let site = Site::new();
    add_alice(&site);
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let ok = login(svc.addr, "alice", PASSWORD).await;
    assert_eq!(ok.status, 200);
    let (cookie, csrf) = (
        cookie_pair(&ok),
        ok.json()["csrf_token"].as_str().unwrap().to_owned(),
    );
    svc.shutdown().await.1.unwrap();

    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let who = request(
        svc.addr,
        "GET",
        "/api/v1/session",
        &[("Cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(who.status, 200, "{}", who.head);
    assert_eq!(
        who.json()["csrf_token"],
        csrf,
        "the same key derives the same token"
    );
    svc.shutdown().await.1.unwrap();
}

/// The UI bundle composes with the session routes: `/` is the bundle, and the bootstrap carries
/// its id; both ride the one router, so the header layer wraps the login too.
#[tokio::test(flavor = "multi_thread")]
async fn the_ui_bundle_and_the_session_routes_compose() {
    let ui = bundle();
    let site = Site::with_ui(Some(ui.path()));
    add_alice(&site);
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let root = request(svc.addr, "GET", "/", &[], "").await;
    assert_eq!(root.status, 200, "{}", root.head);
    let ok = login(svc.addr, "alice", PASSWORD).await;
    assert_eq!(ok.status, 200, "{} {}", ok.head, ok.body);
    let id = ok.json()["ui_bundle"].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 16);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    for r in [&root, &ok] {
        assert!(
            !r.headers("content-security-policy").is_empty()
                && !r.headers("x-content-type-options").is_empty(),
            "the #288 header layer is outermost: {}",
            r.head
        );
    }
    svc.shutdown().await.1.unwrap();
}

/// An `Origin` that is not in the derived set is refused, and so is a cross-port one: the set is
/// the loopback origins at the port the listener is really bound to.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_origins_of_the_bound_port_may_log_in() {
    let site = Site::new();
    add_alice(&site);
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let port = svc.addr.port();
    let other = port.wrapping_add(1).max(1024);
    let body = serde_json::json!({"username": "alice", "password": PASSWORD}).to_string();
    for (origin, want) in [
        (format!("http://127.0.0.1:{port}"), 200),
        (format!("http://localhost:{port}"), 200),
        (format!("http://[::1]:{port}"), 200),
        (format!("http://127.0.0.1:{other}"), 403),
        ("https://evil.example".to_owned(), 403),
        (format!("http://192.0.2.10:{port}"), 403),
        ("null".to_owned(), 403),
    ] {
        let r = request(
            svc.addr,
            "POST",
            "/api/v1/session",
            &[("Origin", &origin), ("Content-Type", "application/json")],
            &body,
        )
        .await;
        assert_eq!(r.status, want, "{origin}: {}", r.head);
    }
    // No Origin at all is refused too (the login-CSRF defence).
    let r = request(
        svc.addr,
        "POST",
        "/api/v1/session",
        &[("Content-Type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(r.status, 403);
    svc.shutdown().await.1.unwrap();
}

/// Recording continues and the token API answers while the session routes answer 503, when the
/// `auth_keys` row is corrupt; one error line names a fixed code and nothing else.
#[tokio::test(flavor = "current_thread")]
async fn a_corrupt_auth_keys_row_disables_only_the_session_routes() {
    let _serial = LOGS.lock().await;
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let site = Site::new();
    add_alice(&site);
    Index::open(site.config.database_path())
        .unwrap()
        .plant_malformed_csrf_key()
        .unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera("cam-ok", "192.0.2.10"),
                source: Fake::Live(Some(rx)),
                sub: None,
            }],
            quick(),
        )
        .await;
    for f in frames(0, 12, now_ms() - 3_600_000) {
        tx.send(f).unwrap();
    }
    eventually("a segment is recorded", || async {
        site.files(".mp4") == 1
    })
    .await;
    eventually("the segment is listed by the token API", || async {
        let (status, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
        status == 200 && body["segments"].as_array().is_some_and(|s| !s.is_empty())
    })
    .await;

    let origin = format!("http://{}", svc.addr);
    let get = request(svc.addr, "GET", "/api/v1/session", &[], "").await;
    assert_eq!(get.status, 503, "{}", get.head);
    assert_eq!(get.json()["error"], "unavailable");
    assert_eq!(get.headers("set-cookie").len(), 0);
    let post = login(svc.addr, "alice", PASSWORD).await;
    assert_eq!(post.status, 503, "{}", post.head);
    assert_eq!(post.headers("set-cookie").len(), 0);
    let prefs = request(
        svc.addr,
        "GET",
        "/api/v1/me/preferences",
        &[("Origin", &origin)],
        "",
    )
    .await;
    assert_eq!(prefs.status, 503);
    // The token API is untouched and still needs its token.
    assert_eq!(
        request(svc.addr, "GET", "/api/v1/storage", &[], "")
            .await
            .status,
        401
    );
    assert_eq!(svc.get("/api/v1/storage").await.0, 200);

    let errors: Vec<String> = capture
        .text()
        .lines()
        .filter(|l| l.contains("ERROR"))
        .map(str::to_owned)
        .collect();
    // Every ERROR line of the capture: the one at start-up and none from the refused requests.
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("auth_keys_corrupt"), "{errors:?}");
    svc.shutdown().await.1.unwrap();
}

/// A first start on a fresh index logs no error.
#[tokio::test(flavor = "current_thread")]
async fn a_healthy_start_logs_no_error_about_the_sessions() {
    let _serial = LOGS.lock().await;
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let site = Site::new();
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    assert_eq!(
        request(svc.addr, "GET", "/api/v1/session", &[], "")
            .await
            .status,
        401
    );
    svc.shutdown().await.1.unwrap();
    assert!(!capture.text().contains("ERROR"), "{}", capture.text());
}

/// The accept loop gives every request the socket's own peer address as `ConnectInfo` (what the
/// login's plain-HTTP rule and throttle read), whatever the request says about itself.
#[tokio::test(flavor = "multi_thread")]
async fn every_request_carries_the_peer_of_its_socket() {
    /// Reads one response whole: until the head is complete and `Content-Length` body bytes follow.
    async fn read_one_response(s: &mut TcpStream) -> String {
        let mut got = Vec::new();
        loop {
            let mut chunk = [0u8; 256];
            let n = s.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed before a whole response: {got:?}");
            got.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&got).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let want = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    return body.to_owned();
                }
            }
        }
    }
    use axum::extract::{ConnectInfo, Request};
    let router = axum::Router::new().fallback(|req: Request| async move {
        req.extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map_or_else(|| "none".to_owned(), |c| c.0.to_string())
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        listener,
        router,
        HttpLimits::default(),
        ConnectionStats::default(),
        stop.clone(),
    ));
    for _ in 0..2 {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let mine = s.local_addr().unwrap();
        // Two keep-alive requests on the one connection, with headers that pretend otherwise.
        let req = "GET /x HTTP/1.1\r\nHost: x\r\nX-Forwarded-For: 192.0.2.99\r\nForwarded: for=192.0.2.98\r\n\r\n";
        for _ in 0..2 {
            s.write_all(req.as_bytes()).await.unwrap();
            let text = read_one_response(&mut s).await;
            assert!(text.ends_with(&mine.to_string()), "{text} vs {mine}");
        }
    }
    stop.cancel();
    task.await.unwrap();
}

/// A stream with no peer address (the in-memory pipe of the paused-clock tests) gives the request
/// no `ConnectInfo`, so the login fails closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_without_peers_gives_requests_no_connect_info() {
    use axum::extract::{ConnectInfo, Request};
    struct Anonymous(TcpListener);
    impl Accept for Anonymous {
        type Stream = TcpStream;
        async fn accept(&mut self) -> std::io::Result<TcpStream> {
            self.0.accept().await.map(|(s, _)| s)
        }
    }
    let router = axum::Router::new().fallback(|req: Request| async move {
        req.extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map_or_else(|| "none".to_owned(), |c| c.0.to_string())
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        Anonymous(listener),
        router,
        HttpLimits::default(),
        ConnectionStats::default(),
        stop.clone(),
    ));
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).await.unwrap();
    assert!(text.ends_with("none"), "{text}");
    stop.cancel();
    task.await.unwrap();
}

/// A listener that says it terminates TLS (the socket is plain here; the flag is what the session
/// routes read) implies the `https` loopback origins, not the `http` ones.
#[tokio::test(flavor = "multi_thread")]
async fn a_tls_listener_derives_https_origins_and_no_http_ones() {
    struct Tls(TcpListener);
    impl Accept for Tls {
        type Stream = TcpStream;
        const TLS: bool = true;
        async fn accept(&mut self) -> std::io::Result<TcpStream> {
            self.0.accept().await.map(|(s, _)| s)
        }
        fn peer(stream: &TcpStream) -> Option<SocketAddr> {
            stream.peer_addr().ok()
        }
        fn local_addr(&self) -> Option<SocketAddr> {
            self.0.local_addr().ok()
        }
    }
    let site = Site::new();
    add_alice(&site);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = site.start_on(
        Vec::<CameraInput<Fake>>::new(),
        quick(),
        Tls(listener),
        addr,
        StatvfsUsage,
    );
    let body = serde_json::json!({"username": "alice", "password": PASSWORD}).to_string();
    for (origin, want) in [
        (format!("https://127.0.0.1:{}", addr.port()), 200),
        (format!("http://127.0.0.1:{}", addr.port()), 403),
    ] {
        let r = request(
            addr,
            "POST",
            "/api/v1/session",
            &[("Origin", &origin), ("Content-Type", "application/json")],
            &body,
        )
        .await;
        assert_eq!(r.status, want, "{origin}: {}", r.head);
    }
    svc.shutdown().await.1.unwrap();
}

// ---- the TLS listener and the session layer (#295) ----

mod tls_295 {
    use super::*;
    use crate::wiring::tls::tests::{Pki, write_pair};
    use crate::wiring::tls::{Hangup, TlsListener, load};
    use wardenlens_tls::TlsAcceptor;

    /// The `[api]` lines that say the service has TLS files (only the config reads them here: the
    /// listener is handed to `run` already built).
    const TLS_KEYS: &str = "tls_cert_file = \"/srv/wardenlens/tls/cert.pem\"\n\
                            tls_key_file = \"/srv/wardenlens/tls/key.pem\"";

    /// The address every connection of the test listeners claims to come from: a LAN host
    /// (TEST-NET-1), not loopback.
    fn lan_peer() -> SocketAddr {
        "192.0.2.7:4000".parse().unwrap()
    }

    struct NeverHup;

    impl Hangup for NeverHup {
        async fn hangup(&mut self) {
            std::future::pending::<()>().await;
        }
    }

    /// The real TLS listener, with every peer reported as [`lan_peer`].
    struct LanTls(TlsListener);

    impl Accept for LanTls {
        type Stream = TcpStream;
        const TLS: bool = true;

        async fn accept(&mut self) -> std::io::Result<TcpStream> {
            self.0.accept().await
        }

        fn peer(_: &TcpStream) -> Option<SocketAddr> {
            Some(lan_peer())
        }

        fn local_addr(&self) -> Option<SocketAddr> {
            self.0.local_addr()
        }

        fn acceptor(&self) -> Option<TlsAcceptor> {
            self.0.acceptor()
        }
    }

    /// A plain listener with the same claim: the control.
    struct LanPlain(TcpListener);

    impl Accept for LanPlain {
        type Stream = TcpStream;

        async fn accept(&mut self) -> std::io::Result<TcpStream> {
            self.0.accept().await.map(|(s, _)| s)
        }

        fn peer(_: &TcpStream) -> Option<SocketAddr> {
            Some(lan_peer())
        }

        fn local_addr(&self) -> Option<SocketAddr> {
            self.0.local_addr().ok()
        }
    }

    fn login_body() -> String {
        serde_json::json!({"username": "alice", "password": PASSWORD}).to_string()
    }

    /// A login from a non-loopback peer: refused `insecure_transport` on a plain listener, served
    /// over the TLS listener, whose cookie is `__Host-` and `Secure` (ADR 0009 sections 5.1 and 8.7).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_from_a_lan_peer_is_served_over_tls_with_a_secure_cookie_and_refused_over_plain_http()
     {
        let site = Site::with_net(TLS_KEYS, "");
        add_alice(&site);
        let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
        let files = write_pair(dir.path(), &pki.leaf());
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let tls = TlsListener::start(
            tcp,
            load(&files).unwrap(),
            files,
            (Duration::from_secs(3600), NeverHup),
        )
        .unwrap();
        let svc = site.start_on(
            Vec::<CameraInput<Fake>>::new(),
            quick(),
            LanTls(tls),
            addr,
            StatvfsUsage,
        );
        let origin = format!("https://127.0.0.1:{}", addr.port());
        let headers = [
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ];
        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut s = pki.client(&[b"http/1.1"]).connect(tcp).await.unwrap();
        let r = exchange(
            &mut s,
            "POST",
            "/api/v1/session",
            &headers,
            &login_body(),
            true,
        )
        .await;
        assert_eq!(r.status, 200, "{} {}", r.head, r.body);
        let set = r.headers("set-cookie");
        assert_eq!(set.len(), 1, "{}", r.head);
        assert!(set[0].starts_with("__Host-wl_session="), "{}", set[0]);
        assert!(set[0].contains(" Secure;"), "{}", set[0]);
        svc.shutdown().await.1.unwrap();

        // The control: the same peer over a plain listener is refused, the same request.
        let plain = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let paddr = plain.local_addr().unwrap();
        let svc = site.start_on(
            Vec::<CameraInput<Fake>>::new(),
            quick(),
            LanPlain(plain),
            paddr,
            StatvfsUsage,
        );
        let origin = format!("http://127.0.0.1:{}", paddr.port());
        let headers = [
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ];
        let r = request(paddr, "POST", "/api/v1/session", &headers, &login_body()).await;
        assert_eq!(r.status, 403, "{} {}", r.head, r.body);
        assert!(r.body.contains("insecure_transport"), "{}", r.body);
        svc.shutdown().await.1.unwrap();
    }
}

/// #877: a restart applies a shortened limit to the sessions that exist, and a role change on the
/// host ends the user's session (ADR 0020 sections 1 and 2).
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_applies_the_limits_and_a_role_change_ends_the_session() {
    let mut site = Site::new();
    add_alice(&site);
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let ok = login(svc.addr, "alice", PASSWORD).await;
    let cookie = cookie_pair(&ok);
    let end = |r: &Reply| r.json()["idle_expires_at_ms"].as_i64().unwrap();
    assert!(
        ok.headers("set-cookie")[0].ends_with("Max-Age=34560000"),
        "{}",
        ok.head
    );
    let long = end(&ok);
    svc.shutdown().await.1.unwrap();

    // The same site with one more line in its config.
    let t = site.dir.path().display().to_string();
    site.config = Config::from_toml_str(&format!(
        "[api]\nlisten = \"127.0.0.1:8080\"\n[auth]\nsession_idle_secs = 3600\n\
         [storage]\nhot_root = \"{t}/hot\"\narchive_root = \"{t}/archive\"\n\
         [recording]\nsegment_target_secs = 10\n[database]\npath = \"{t}/state/index.db\"\n\
         [secrets]\nkey_file = \"{t}/keys/k\"\n"
    ))
    .unwrap();
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let get = |addr| {
        let headers = [("Cookie", cookie.as_str())];
        async move { request(addr, "GET", "/api/v1/session", &headers, "").await }
    };
    let who = get(svc.addr).await;
    assert_eq!(who.status, 200, "{}", who.head);
    assert_eq!(cookie_pair(&who), cookie, "the same id again");
    assert_eq!(long - end(&who), (34_560_000 - 3600) * 1000);
    svc.shutdown().await.1.unwrap();

    Index::open(site.config.database_path())
        .unwrap()
        .change_user(
            &HOST,
            &UserRef::Name(Username::parse("alice").unwrap()),
            &UserChange::Role(Role::Viewer),
            UnixMs::new(1_700_000_000_000).unwrap(),
        )
        .unwrap();
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    assert_eq!(get(svc.addr).await.status, 401);
    svc.shutdown().await.1.unwrap();
}
