//! Adversary round 3 of #301 after the #471 merge: the e2e router-over-fakes is built with
//! `router_with_sessions` and without `with_live`, so `GET /api/v1/cameras/{id}/live` must still be
//! routed, authenticated by the real layer (CSRF for a cookie caller, `HEAD` refused) and answer the
//! documented `503` for a known camera (never a hang, never a stream). No Chrome.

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

const GUARD: Duration = Duration::from_secs(20);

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

async fn login(s: &Server) -> (String, String) {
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
    let body = &text[text.find("\r\n\r\n").unwrap() + 4..];
    let json: serde_json::Value = serde_json::from_str(body).unwrap();
    let csrf = json["csrf_token"]
        .as_str()
        .expect("no csrf_token")
        .to_owned();
    (cookie.split(';').next().unwrap().to_owned(), csrf)
}

fn get(port: u16, method: &str, path: &str, extra: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Connection: close\r\n\r\n"
    )
}

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-a", "Front")
        .unwrap()
}

#[tokio::test]
async fn the_live_route_on_the_e2e_router_is_authenticated_and_503_without_live_settings() {
    let s = start(&world()).await;
    let p = s.port();
    let path = "/api/v1/cameras/cam-a/live";
    let (status, text) = raw(p, get(p, "GET", path, "")).await;
    assert_eq!(status, 401, "{text}");
    let (cookie, csrf) = login(&s).await;
    let no_csrf = format!("Cookie: {cookie}\r\n");
    let (status, text) = raw(p, get(p, "GET", path, &no_csrf)).await;
    assert_eq!(status, 403, "{text}");
    assert!(text.contains("csrf_failed"), "{text}");
    let full = format!("Cookie: {cookie}\r\nX-Wardenlens-Csrf: {csrf}\r\n");
    let (status, text) = raw(p, get(p, "GET", path, &full)).await;
    assert_eq!(status, 503, "{text}");
    let (status, text) = raw(p, get(p, "GET", "/api/v1/cameras/nope/live", &full)).await;
    assert_eq!(status, 404, "{text}");
    let (status, text) = raw(p, get(p, "HEAD", path, &full)).await;
    assert_eq!(status, 405, "{text}");
    let (status, text) = raw(
        p,
        get(p, "POST", path, &format!("{full}Content-Length: 0\r\n")),
    )
    .await;
    assert_eq!(status, 405, "{text}");
    tokio::time::timeout(GUARD, s.stop())
        .await
        .expect("stop hung");
}
