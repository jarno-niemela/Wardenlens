//! #653 round 4 adversary: a revoke that lands while the Recent page's event socket is between connections. The server's
//! `4401` only reaches an open socket; a reconnect under a revoked session is refused at the upgrade with `401`, which the
//! browser reports as `1006` (the link's own module docs say so). The link treats that as a plain drop and retries for
//! ever, so the page stays "signed in" with a dead feed, the W2b symptom #653 fixes for the open socket.
//!
//! The socket is dropped from the page itself: a `Proxy` over `WebSocket`, installed on the login page before the app opens
//! its socket (the app navigates in place, so the page's script context survives), keeps the last socket in `__wlSocket`;
//! the test closes it with code 4000 (a retried close, `close_action`). The control row shows the drop is recovered when the
//! session is valid, so the method itself works.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is ignored and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::click;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, LiveHub, START_UNIX_MS, World, dist, password};

/// A hang guard only (TEST-5 (a)): two tests and two browser permits, so no permit queue; measured on a shared host
/// (load 3 to 8 on 4 cores): the control about 3 s, the revoke row 47 s (it waits out its 45 s condition when it fails).
const GUARD: Duration = Duration::from_secs(600);
/// ADR 0007 W2b: a revoke shows the login prompt within one re-validation period (30 s); 15 s of slack for the backoff.
const LOGIN_WAIT: Duration = Duration::from_secs(45);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const SOCKET: &str = "/api/v1/events/ws";
const SYNCED: &str = "document.getElementById('recent-page')?.dataset.live === 'synced'";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_event(&EventSeed {
            id: 1,
            camera: "cam-sub",
            kind: "person",
            started_at_ms: START_UNIX_MS - 60_000,
            ended_at_ms: Some(START_UNIX_MS - 30_000),
        })
        .unwrap()
}

/// Signs in through the login form with `next=/recent`, with the `WebSocket` proxy installed first, and waits for the
/// socket's snapshot and the page's loads (as `revoke_653.rs` does).
async fn open_recent(f: &Fixture) {
    f.open("/login?next=%2Frecent").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    f.page()
        .evaluate(
            "(() => { const W = window.WebSocket; window.WebSocket = new Proxy(W, { construct(t, a) { const s = Reflect.construct(t, a); window.__wlSocket = s; return s; } }); return true; })()",
        )
        .await
        .unwrap();
    for (id, value) in [
        ("login-username", "viewer-1"),
        ("login-password", password()),
    ] {
        f.page()
            .evaluate(&format!(
                "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return e.value; }})()"
            ))
            .await
            .unwrap();
    }
    click(&f.page(), f.browser().layers(), "#login-submit").await;
    f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
    f.wait_for(SYNCED).await.unwrap();
    f.wait_for(
        "document.getElementById('recent-page')?.dataset.load === 'ready' && performance.getEntriesByType('resource').some((e) => e.name.includes('/events') && !/[?&]to=/.test(e.name))",
    )
    .await
    .unwrap();
    let proxied = f
        .page()
        .evaluate("window.__wlSocket instanceof WebSocket && window.__wlSocket.readyState === 1")
        .await
        .unwrap();
    assert_eq!(proxied, true, "the page's socket went through the proxy");
}

/// Drops the page's open socket with a retried close code and waits until the page has seen it.
async fn drop_socket(f: &Fixture) {
    f.page()
        .evaluate("(() => { window.__wlSocket.close(4000); return true; })()")
        .await
        .unwrap();
    f.wait_for(&format!("!({SYNCED})")).await.unwrap();
}

async fn run(revoke: bool) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            open_recent(f).await;
            if revoke {
                // The session ends while the socket is between connections: no open socket for the server's 4401.
                assert_eq!(f.world().end_sessions(), 1);
                drop_socket(f).await;
                // The link tries again (a second upgrade, refused because the session is gone) ...
                f.world().wait_for_requests(SOCKET, 2).await;
                // ... and W2b says the page shows the login prompt.
                let shown = f
                    .page()
                    .wait_for_within(&format!("{READY} === 'login'"), LOGIN_WAIT)
                    .await;
                let what = f
                    .page()
                    .evaluate("location.pathname + ' live=' + document.getElementById('recent-page')?.dataset.live")
                    .await
                    .unwrap();
                let upgrades = f.world().requests().iter().filter(|r| r.starts_with(SOCKET)).count();
                assert!(
                    shown.is_ok(),
                    "a revoked session shows the login prompt (ADR 0007 W2b), also when the revoke found no open socket; \
                     the page is {what} after {upgrades} socket upgrades: {shown:?}"
                );
            } else {
                drop_socket(f).await;
                f.world().wait_for_requests(SOCKET, 2).await;
                f.wait_for(SYNCED).await.unwrap();
            }
        })
        .await
        .unwrap();
        drop(hub);
    })
    .await
    .expect("the test hung");
}

/// Control: with a valid session the dropped socket reconnects and the page syncs again.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv653r4_a_dropped_socket_under_a_valid_session_reconnects() {
    run(false).await;
}

/// The defect: a revoke while the socket is between connections leaves Recent signed in, reconnecting for ever.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv653r4_a_revoke_while_the_recent_socket_is_down_shows_the_login() {
    run(true).await;
}
