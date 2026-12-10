//! Unit tests of `server`: the real router over the fakes, reached over a real loopback socket. No Chrome.

use std::time::Duration;

use wardenlens_core::user::Role;

use super::*;
use crate::bundle::synthetic_bundle;
use crate::testkit::http;
use crate::world::password;

const SCRIPT: &str = "document.title = 'planted';";

fn world() -> World {
    World::new().with_user("viewer-1", Role::Viewer).unwrap()
}

async fn start(world: &World) -> (Server, String) {
    let mut script_path = String::new();
    let ui = synthetic_bundle(
        |paths| {
            script_path = paths[0].clone();
            format!(
                "<!doctype html><title>t</title><script src=\"{}\"></script>",
                paths[0]
            )
        },
        &[("planted", "js", SCRIPT.as_bytes())],
    )
    .unwrap();
    (Server::start(world, ui).await.unwrap(), script_path)
}

fn addr(s: &Server) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, s.port()))
}

fn login_body(user: &str, pw: &str) -> Vec<u8> {
    serde_json::json!({"username": user, "password": pw})
        .to_string()
        .into_bytes()
}

#[test]
fn the_browser_limit_is_two() {
    assert_eq!(E2E_BROWSERS, 2);
    assert_eq!(browser_permits().available(), E2E_BROWSERS);
}

#[tokio::test]
async fn a_server_listens_on_loopback_on_an_ephemeral_port_never_8080() {
    let w = world();
    let (a, _) = start(&w).await;
    let (b, _) = start(&w).await;
    assert_ne!(a.port(), 0);
    assert_ne!(a.port(), 8080);
    assert_ne!(a.port(), b.port(), "one listener per test");
    assert_eq!(a.origin(), format!("http://127.0.0.1:{}", a.port()));
    assert_eq!(a.url("/x"), format!("http://127.0.0.1:{}/x", a.port()));
}

/// The planted page is served by the real router, so it carries the production headers: the CSP of
/// ADR 0010 section 5 with `default-src 'none'` and `connect-src 'self'`.
#[tokio::test]
async fn the_planted_index_and_script_are_served_with_the_production_csp() {
    let (s, script) = start(&world()).await;
    let index = http(addr(&s), "GET", "/", &[], b"").await;
    assert_eq!(index.status, 200);
    assert!(index.text().contains(&script), "{}", index.text());
    let csp = index
        .header("content-security-policy")
        .expect("no CSP header");
    for directive in [
        "default-src 'none'",
        "connect-src 'self'",
        "script-src 'self'",
        "frame-ancestors 'none'",
    ] {
        assert!(csp.contains(directive), "{directive} missing from {csp}");
    }
    assert!(!csp.contains("unsafe-inline"), "{csp}");
    let js = http(addr(&s), "GET", &script, &[], b"").await;
    assert_eq!(js.status, 200);
    assert_eq!(js.text(), SCRIPT);
    assert!(
        js.header("content-type")
            .unwrap()
            .starts_with("text/javascript")
    );
    assert!(js.header("content-security-policy").is_some());
    let missing = http(
        addr(&s),
        "GET",
        "/assets/nope-0000000000000000.js",
        &[],
        b"",
    )
    .await;
    assert_eq!(missing.status, 404);
    s.stop().await;
}

/// The login goes through the real verify: the committed password against the committed PHC string.
#[tokio::test]
async fn the_synthetic_password_logs_in_through_the_real_route_and_a_wrong_one_does_not() {
    let w = world();
    let (s, _) = start(&w).await;
    let origin = s.origin();
    let ok = http(
        addr(&s),
        "POST",
        "/api/v1/session",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ],
        &login_body("viewer-1", password()),
    )
    .await;
    assert_eq!(ok.status, 200, "{}", ok.text());
    let cookie = ok.header("set-cookie").expect("no session cookie");
    assert!(cookie.starts_with("wl_session="), "{cookie}");
    assert!(
        !cookie.contains("Secure"),
        "plain HTTP on loopback: {cookie}"
    );
    assert_eq!(
        w.session_count(),
        1,
        "the session is in the world's fake store"
    );
    let wrong = http(
        addr(&s),
        "POST",
        "/api/v1/session",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ],
        &login_body("viewer-1", "not the password"),
    )
    .await;
    assert_eq!(wrong.status, 401, "{}", wrong.text());
    assert_eq!(w.session_count(), 1);
    s.stop().await;
}

/// `World::end_sessions` makes the real route answer `401` to the cookie it had accepted, and a new login works again.
#[tokio::test]
async fn ending_the_sessions_makes_the_real_route_answer_401_to_the_old_cookie() {
    let w = world();
    let (s, _) = start(&w).await;
    let origin = s.origin();
    let login = http(
        addr(&s),
        "POST",
        "/api/v1/session",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ],
        &login_body("viewer-1", password()),
    )
    .await;
    assert_eq!(login.status, 200, "{}", login.text());
    let cookie = login.header("set-cookie").expect("no cookie");
    let pair = cookie.split(';').next().expect("cookie pair").to_owned();
    let get = async || {
        http(
            addr(&s),
            "GET",
            "/api/v1/session",
            &[("Cookie", pair.as_str())],
            &[],
        )
        .await
    };
    assert_eq!(get().await.status, 200, "the session is live");
    assert_eq!(w.end_sessions(), 1);
    assert_eq!(w.session_count(), 0);
    assert_eq!(get().await.status, 401, "the old cookie is refused");
    assert_eq!(w.end_sessions(), 0, "nothing left to end");
    s.stop().await;
}

/// The `Origin` rule is exercised for real: the page's origin is the allowed one, any other is refused.
#[tokio::test]
async fn a_login_from_another_origin_is_refused_by_the_real_origin_rule() {
    let w = world();
    let (s, _) = start(&w).await;
    let other = format!("http://127.0.0.1:{}", s.port().wrapping_add(1));
    for origin in [
        other.as_str(),
        "http://127.0.0.2:1",
        "https://127.0.0.1",
        "null",
    ] {
        let r = http(
            addr(&s),
            "POST",
            "/api/v1/session",
            &[("Origin", origin), ("Content-Type", "application/json")],
            &login_body("viewer-1", password()),
        )
        .await;
        assert_eq!(r.status, 403, "{origin}: {}", r.text());
    }
    assert_eq!(w.session_count(), 0);
    s.stop().await;
}

#[tokio::test]
async fn two_servers_have_two_worlds_and_nothing_is_shared() {
    let (wa, wb) = (world(), world());
    let (a, _) = start(&wa).await;
    let (b, _) = start(&wb).await;
    let origin = a.origin();
    let r = http(
        addr(&a),
        "POST",
        "/api/v1/session",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ],
        &login_body("viewer-1", password()),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(wa.session_count(), 1);
    assert_eq!(wb.session_count(), 0);
    // The other server does not accept the first server's origin.
    let r = http(
        addr(&b),
        "POST",
        "/api/v1/session",
        &[
            ("Origin", origin.as_str()),
            ("Content-Type", "application/json"),
        ],
        &login_body("viewer-1", password()),
    )
    .await;
    assert_eq!(r.status, 403);
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_stopped_server_refuses_connections() {
    let (s, _) = start(&world()).await;
    let a = addr(&s);
    s.stop().await;
    let refused = tokio::time::timeout(Duration::from_secs(30), tokio::net::TcpStream::connect(a))
        .await
        .expect("the connect hung");
    assert!(refused.is_err(), "the listener outlived stop()");
}

#[tokio::test]
async fn a_dropped_server_stops_listening_with_its_test() {
    let (s, _) = start(&world()).await;
    let a = addr(&s);
    drop(s);
    // The abort is delivered at the task's next poll: yield until the listener is gone, under a guard.
    let gone = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if tokio::net::TcpStream::connect(a).await.is_err() {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(gone.is_ok(), "the listener outlived the dropped Server");
}

// ---- the browser permits ----

#[tokio::test]
async fn permits_are_bounded_and_released_on_drop() {
    let p = Permits::new(2);
    let a = p.acquire().await.unwrap();
    let b = p.acquire().await.unwrap();
    assert_eq!(p.available(), 0);
    // A third waits: it completes only after a permit is dropped.
    let waiting = {
        let p = p.clone();
        tokio::spawn(async move { p.acquire().await.map(drop) })
    };
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished(), "a third holder got in");
    drop(a);
    tokio::time::timeout(Duration::from_secs(30), waiting)
        .await
        .expect("the waiter never got the freed permit")
        .unwrap()
        .unwrap();
    drop(b);
    assert_eq!(p.available(), 2);
}

#[tokio::test]
async fn the_process_wide_permits_belong_to_no_runtime() {
    // Taken on one runtime and released on another: a permit does not die with the first test's runtime.
    let permit = std::thread::spawn(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async { browser_permits().acquire().await.unwrap() })
    })
    .join()
    .unwrap();
    let before = browser_permits().available();
    drop(permit);
    assert_eq!(browser_permits().available(), before + 1);
}

/// `Error::Router` names the cause (ERR-6): a closed semaphore says so.
#[tokio::test]
async fn a_closed_semaphore_is_a_router_error_naming_it() {
    let p = Permits::new(1);
    p.0.close();
    let err = p.acquire().await.unwrap_err();
    assert!(
        matches!(&err, Error::Router(m) if m.contains("semaphore was closed")),
        "{err}"
    );
}
