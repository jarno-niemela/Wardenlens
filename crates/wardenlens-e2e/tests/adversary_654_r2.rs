//! Adversary round 2 for #654: `World::wait_for_path_requests` through the public API against a real loopback server
//! (no Chrome). Exact path, query handling, and wakeups when more than one wait is pending.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns (clippy.toml in-tests allowances do not reach them)"
)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Server, World, synthetic_bundle};

/// A real-clock hang guard only (TEST-5): every wait here is met by a request the test has already had answered, so a
/// correct helper resolves at once; 30 s is the floor.
const GUARD: Duration = Duration::from_secs(30);
/// The bound for "this wait must NOT resolve": the paused-free check is only that it is still pending after the server
/// has answered every request the test made (the log push happens before the answer).
const PENDING: Duration = Duration::from_millis(200);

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

/// One `GET` on a fresh connection, read to EOF (`Connection: close`). The server logs the request before it answers, so
/// once this returns the log holds it.
async fn hit(port: u16, target: &str) {
    let fut = async move {
        let mut s = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await
            .unwrap();
        s.write_all(
            format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.unwrap();
        assert!(buf.starts_with(b"HTTP/1.1 "), "{buf:?}");
    };
    tokio::time::timeout(GUARD, fut).await.expect("hang");
}

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-a", "Front")
        .unwrap()
}

#[tokio::test]
async fn path_wait_counts_the_exact_path_with_or_without_a_query_and_ignores_siblings() {
    let w = world();
    let s = start(&w).await;
    let p = s.port();
    // Siblings: a sub-route, a trailing slash, a longer name sharing the prefix. None is the list route.
    hit(p, "/api/v1/cameras/cam-a").await;
    hit(p, "/api/v1/cameras/").await;
    hit(p, "/api/v1/camerasx").await;
    assert!(
        tokio::time::timeout(PENDING, w.wait_for_path_requests("/api/v1/cameras", 1))
            .await
            .is_err(),
        "a sibling met the exact-path wait: {:?}",
        w.requests()
    );
    // The exact path, with an empty query and with a real one, counts.
    hit(p, "/api/v1/cameras?").await;
    hit(p, "/api/v1/cameras?a=1?b=2").await;
    tokio::time::timeout(GUARD, w.wait_for_path_requests("/api/v1/cameras", 2))
        .await
        .expect("the exact path with a query did not count");
    assert!(
        tokio::time::timeout(PENDING, w.wait_for_path_requests("/api/v1/cameras", 3))
            .await
            .is_err()
    );
    // n = 0 is met at once.
    tokio::time::timeout(GUARD, w.wait_for_path_requests("/nothing", 0))
        .await
        .expect("n = 0 must resolve at once");
    s.stop().await;
}

/// Two waits pending at once (a test that `join!`s a path wait with a prefix wait, or two fixtures sharing one world): one
/// request that meets both must wake both. `RequestLog::push` wakes with `Notify::notify_one`, which wakes one waiter only
/// and stores no permit while any waiter is registered, so the other wait is never re-checked and hangs until some
/// unrelated later request arrives.
#[tokio::test]
async fn one_request_that_meets_two_pending_waits_wakes_both() {
    let w = world();
    let s = start(&w).await;
    let p = s.port();
    let (one, two) = (w.clone(), w.clone());
    let first = tokio::spawn(async move { one.wait_for_path_requests("/api/v1/health", 1).await });
    let second = tokio::spawn(async move { two.wait_for_requests("/api/v1/health", 1).await });
    // Let both register (current-thread runtime: the spawned tasks run when this one yields); then one request.
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    hit(p, "/api/v1/health").await;
    let both = tokio::time::timeout(GUARD, async {
        first.await.unwrap();
        second.await.unwrap();
    })
    .await;
    assert!(
        both.is_ok(),
        "one of two pending waits was never woken although the log met it: {:?}",
        w.requests()
    );
    s.stop().await;
}

mod common;

/// A refused event socket upgrade alone is not a `401` that ends the session: it is a close 1006, which reconnects
/// (`event_stream::close_action`), so Live stays on Live. The earlier page's upgrade is in the log before the before-count,
/// and the reconnect is waited for on the request log alone. No clock is moved: the page's backoff is a real `setTimeout`
/// (`web::sleep_ms`, a 5 to 7.5 s floor), so this test waits on the real reconnect backoff, bounded by its guard (90 s,
/// measured at 8 s idle). The `/live` document count proves the second upgrade came from the same document (a reconnect,
/// not a second page load).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv654_r2_a_refused_upgrade_reconnects_from_the_same_document_and_keeps_the_session() {
    use wardenlens_e2e::{Fixture, START_GUARD, dist, password};
    const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
    fn ws_count(f: &Fixture) -> usize {
        f.world()
            .requests()
            .iter()
            .filter(|r| r.split('?').next() == Some("/api/v1/events/ws"))
            .count()
    }
    let w = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap();
    // A real-clock hang guard (TEST-5): the slowest idle run measured 8.0 s on a shared 4-core host, so 10x is 80 s.
    tokio::time::timeout(START_GUARD.saturating_add(Duration::from_secs(90)), async {
        let f = Fixture::start(w, dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            let page = f.page();
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            for (id, v) in [("login-username", "viewer-1"), ("login-password", password())] {
                page.evaluate(&format!(
                    "(() => {{ const e = document.getElementById({id:?}); e.value = {v:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return 1; }})()"
                ))
                .await
                .unwrap();
            }
            common::click(&page, f.browser().layers(), "#login-submit").await;
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            // The landing Live's own upgrade is in the log before anything is counted.
            f.world().wait_for_path_requests("/api/v1/events/ws", 1).await;
            f.world().answer_401_on("/api/v1/events/ws");
            let ws_before = ws_count(f);
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            // The new page's first (refused) upgrade, then a reconnect, on the log alone (the backoff is the page's own timer).
            f.world()
                .wait_for_path_requests("/api/v1/events/ws", ws_before + 1)
                .await;
            let docs = f.world().requests().iter().filter(|r| r.split('?').next() == Some("/live")).count();
            f.world()
                .wait_for_path_requests("/api/v1/events/ws", ws_before + 2)
                .await;
            assert_eq!(
                f.world().requests().iter().filter(|r| r.split('?').next() == Some("/live")).count(),
                docs,
                "the second upgrade came from a page load, not a reconnect: {:?}",
                f.world().requests()
            );
            assert_eq!(
                page.evaluate(READY).await.unwrap(),
                serde_json::json!("live"),
                "{:?}",
                f.world().requests()
            );
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live");
            assert_eq!(f.world().session_count(), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
