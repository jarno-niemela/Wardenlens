//! Adversary round 1 for #717: the transient-failure backoff of the capabilities cache inside **one** session, through the
//! real bundle in a real Chrome. The page's monotonic clock (`performance.now()`) is skewed forward by the test, so the
//! 10 s backoff passes without a sleep and no real clock picks a branch; a tile re-asks when the page is hidden and shown.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const CAPABILITIES: &str = "/api/v1/live/capabilities";
const TILE: &str = ".live-tile[data-camera-id=\"cam-sub\"]";

/// The page believes it is on h2, and its `performance.now()` can be moved forward by `window.__wl_skew` milliseconds.
const PRELUDE: &str = "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'h2' }] : real(t)); const now = performance.now.bind(performance); window.__wl_skew = 0; performance.now = () => now() + window.__wl_skew; })();";

const HIDE: &str = "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()";
const SHOW: &str = "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
}

fn capability_requests(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.as_str() == CAPABILITIES)
        .count()
}

fn tile_plays_over(transport: &str) -> String {
    format!(
        "(() => {{ const t = document.querySelector({TILE:?}); return !!t && t.dataset.streamState === 'playing' && t.dataset.transport === {transport:?}; }})()"
    )
}

async fn sign_in_and_open_live(f: &Fixture) {
    f.page()
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": PRELUDE }),
        )
        .await
        .unwrap();
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
    f.open("/live").await.unwrap();
}

/// Hides and shows the page: the tile stops and starts again, and its start asks the cache.
async fn restart_tile(f: &Fixture) {
    f.page().evaluate(HIDE).await.unwrap();
    f.wait_for(&format!(
        "(() => {{ const t = document.querySelector({TILE:?}); return !!t && t.dataset.streamState !== 'playing'; }})()"
    ))
    .await
    .unwrap();
    f.page().evaluate(SHOW).await.unwrap();
}

async fn skew(f: &Fixture, ms: u64) {
    f.page()
        .evaluate(&format!(
            "(() => {{ window.__wl_skew += {ms}; return true; }})()"
        ))
        .await
        .unwrap();
}

/// #717 AC: "A transient 503 is retried after a bounded backoff", without a new session: after the server recovers and the
/// backoff has passed, the next tile start asks again and follows the server's advice (`ws`).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle"]
async fn a_transient_503_is_retried_after_the_backoff_in_the_same_session() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            f.world().answer_503_on(CAPABILITIES);
            sign_in_and_open_live(f).await;
            f.wait_for(&tile_plays_over("http")).await.unwrap();
            assert_eq!(capability_requests(f), 1, "{:?}", f.world().requests());

            // Before the backoff: a restart does not ask again.
            restart_tile(f).await;
            f.wait_for(&tile_plays_over("http")).await.unwrap();
            assert_eq!(capability_requests(f), 1, "asked again inside the backoff");

            // The server recovers and the backoff passes: the next start asks and follows the advice.
            f.world().stop_answering_503_on(CAPABILITIES);
            skew(f, 20_000).await;
            restart_tile(f).await;
            f.wait_for(&tile_plays_over("ws")).await.unwrap();
            assert_eq!(capability_requests(f), 2, "{:?}", f.world().requests());
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A server that keeps answering `503` is asked at most twice in one session, however long the page lives.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle"]
async fn a_server_that_keeps_failing_is_asked_at_most_twice_per_session() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            f.world().answer_503_on(CAPABILITIES);
            sign_in_and_open_live(f).await;
            f.wait_for(&tile_plays_over("http")).await.unwrap();
            for round in 0..4 {
                skew(f, 20_000).await;
                restart_tile(f).await;
                f.wait_for(&tile_plays_over("http")).await.unwrap();
                f.world().wait_for_requests(CAPABILITIES, 1).await;
                assert!(
                    capability_requests(f) <= 2,
                    "round {round}: {:?}",
                    f.world().requests()
                );
            }
            assert_eq!(capability_requests(f), 2, "{:?}", f.world().requests());
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
