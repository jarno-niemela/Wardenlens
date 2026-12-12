//! Adversary round 3 of #631: `World::fail_session_revalidation` must fail only the re-validation lookup
//! (`find_authenticated`), never a request's own lookup: with the switch on, the session bootstrap answers 200, the event
//! socket's upgrade (the cookie's first lookup) still switches protocols, a new login works, and the switch is off by
//! default. No Chrome.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns (clippy.toml in-tests allowances do not reach them); bounded loopback buffers"
)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Server, World, password, synthetic_bundle};

const GUARD: Duration = Duration::from_secs(30);

async fn start(world: &World) -> Server {
    let ui = synthetic_bundle(
        |paths| {
            format!(
                "<!doctype html><title>t</title><script src=\"{}\"></script>",
                paths[0]
            )
        },
        &[("planted", "js", b"document.title = 'x';".as_slice())],
    )
    .unwrap();
    Server::start(world, ui).await.unwrap()
}

/// One request on a fresh connection; returns the status and the raw head. `Connection: close` for
/// plain requests; an upgrade request keeps its own `Connection: Upgrade`, so the read stops at the
/// end of the head.
async fn raw(port: u16, request: String) -> (u16, String) {
    let fut = async move {
        let mut s = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await
            .unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = s.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if buf.len() >= end + 4 + len {
                    break;
                }
            }
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        let status = text
            .split(' ')
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        (status, text)
    };
    tokio::time::timeout(GUARD, fut).await.expect("hang")
}

fn upgrade(port: u16, extra: &str) -> String {
    format!(
        "GET /api/v1/events/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{extra}\r\n"
    )
}

async fn login(s: &Server) -> String {
    let body = serde_json::json!({"username": "viewer-1", "password": password()}).to_string();
    let req = format!(
        "POST /api/v1/session HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        s.port(),
        s.origin(),
        body.len()
    );
    let (status, text) = raw(s.port(), req).await;
    assert_eq!(status, 200, "{text}");
    let cookie = text
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("set-cookie")
                .then(|| v.trim().to_owned())
        })
        .expect("no cookie");
    cookie.split(';').next().unwrap().to_owned()
}

fn get(s: &Server, path: &str, cookie: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
        s.port(),
        s.origin()
    )
}

#[tokio::test]
async fn with_the_revalidation_switch_on_every_request_lookup_and_the_upgrade_still_authenticate() {
    let w = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_events();
    let s = start(&w).await;
    let cookie = login(&s).await;
    w.fail_session_revalidation(true);
    let (status, text) = raw(s.port(), get(&s, "/api/v1/session", &cookie)).await;
    assert_eq!(
        status, 200,
        "the bootstrap's own lookup is untouched: {text}"
    );
    let extra = format!("Cookie: {cookie}\r\nOrigin: {}\r\n", s.origin());
    let (status, text) = raw(s.port(), upgrade(s.port(), &extra)).await;
    assert_eq!(status, 101, "the upgrade's own lookup is untouched: {text}");
    // A second sign-in while the switch is on still works (insert_for_login and the cookie lookup).
    let second = login(&s).await;
    let (status, text) = raw(s.port(), get(&s, "/api/v1/session", &second)).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(w.session_count(), 2);
    w.fail_session_revalidation(false);
    tokio::time::timeout(GUARD, s.stop())
        .await
        .expect("stop hung");
}
