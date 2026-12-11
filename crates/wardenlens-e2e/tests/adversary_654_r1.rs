//! Adversary round 1 for #654: a refused event-socket upgrade alone does not end the session (it is a 1006 close, which
//! reconnects), so the row comments must not name it as the `401` that returns to login. Loopback only, no sleeps.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, Session, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

async fn start() -> Fixture {
    Fixture::start(world(), dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn type_into(page: &Session, id: &str, value: &str) {
    page.evaluate(&format!(
        "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return e.value; }})()"
    ))
    .await
    .unwrap();
}

async fn submit(f: &Fixture, user: &str, pass: &str) {
    let page = f.page();
    type_into(&page, "login-username", user).await;
    type_into(&page, "login-password", pass).await;
    click(&page, f.browser().layers(), "#login-submit").await;
}

fn prefix_count(f: &Fixture, prefix: &str) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.starts_with(prefix))
        .count()
}

/// A refused event socket upgrade is not a `401` that ends the session. In the code a refused upgrade is a close 1006, which reconnects (`event_stream::close_action`); only a `4401` close or a
/// `401` from an `authed_client` call ends it. Here only the upgrade is refused: Live must reconnect (a second upgrade is
/// logged after the fake clock moves past the backoff) and stay on Live.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv654_a_refused_event_socket_upgrade_alone_does_not_end_the_session() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            submit(f, "viewer-1", password()).await;
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            f.world().answer_401_on("/api/v1/events/ws");
            let ws_before = prefix_count(f, "/api/v1/events/ws");
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            f.world()
                .wait_for_requests("/api/v1/events/ws", ws_before + 1)
                .await;
            // Move the page's clock until the link has reconnected: each step is a deterministic fake-clock move, bounded
            // by the hang guard. A link that ended the session would never ask again.
            while prefix_count(f, "/api/v1/events/ws") < ws_before + 2 {
                f.advance(std::time::Duration::from_secs(5)).await.unwrap();
                f.page().evaluate("1").await.unwrap();
            }
            assert_eq!(
                f.page().evaluate(READY).await.unwrap(),
                serde_json::json!("live"),
                "{:?}",
                f.world().requests()
            );
            assert_eq!(f.world().session_count(), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
