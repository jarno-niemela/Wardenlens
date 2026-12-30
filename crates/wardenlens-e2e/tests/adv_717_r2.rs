//! Adversary round 2 for #717: the capabilities fetch that hangs is **aborted** at its timeout (ADR 0008 section 8: "the
//! timeout aborts the fetch, so a retry never overlaps the request it follows and a hung server holds no connection"),
//! through the real bundle in a real Chrome.
//!
//! The page's `fetch` is wrapped before the bundle loads: a request for the capabilities never answers (a hung server)
//! unless its `AbortSignal` fires, and the wrapper records whether a signal was given and whether it fired. The page's
//! `performance.now()` is skewed forward by the test, so the 10 s backoff passes without a sleep. The 5 s timeout is the
//! product's own timer; the request can only end through it (the wrapper never answers), so no real clock picks a branch.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, START_GUARD, World, dist, password};

/// The hang guard: the test runs about 12 s idle (two 5 s product timeouts); more than 10x that, on a shared host.
const GUARD: Duration = START_GUARD.saturating_add(Duration::from_secs(150));

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const TILE: &str = ".live-tile[data-camera-id=\"cam-sub\"]";

/// h2 (so the server's advice would matter), a skewable `performance.now()`, and a `fetch` whose capabilities request
/// hangs until aborted. `window.__wl_caps` lists each such request as `{ signal, aborted }`.
const PRELUDE: &str = "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'h2' }] : real(t)); const now = performance.now.bind(performance); window.__wl_skew = 0; performance.now = () => now() + window.__wl_skew; window.__wl_caps = []; const realFetch = window.fetch.bind(window); window.fetch = function (input, init) { const url = typeof input === 'string' ? input : input.url; if (!String(url).includes('/api/v1/live/capabilities')) { return realFetch(input, init); } const signal = init && init.signal; const rec = { signal: !!signal, aborted: false }; window.__wl_caps.push(rec); return new Promise((resolve, reject) => { if (signal) { const end = () => { rec.aborted = true; reject(new DOMException('aborted', 'AbortError')); }; if (signal.aborted) { end(); } else { signal.addEventListener('abort', end); } } }); }; })();";

const HIDE: &str = "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()";
const SHOW: &str = "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
}

fn tile_plays() -> String {
    format!(
        "(() => {{ const t = document.querySelector({TILE:?}); return !!t && t.dataset.streamState === 'playing'; }})()"
    )
}

async fn caps(f: &Fixture) -> serde_json::Value {
    f.page()
        .evaluate("JSON.stringify(window.__wl_caps)")
        .await
        .unwrap()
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

async fn restart_tile(f: &Fixture) {
    f.page().evaluate(HIDE).await.unwrap();
    f.wait_for(&format!(
        "(() => {{ const t = document.querySelector({TILE:?}); return !!t && t.dataset.streamState !== 'playing'; }})()"
    ))
    .await
    .unwrap();
    f.page().evaluate(SHOW).await.unwrap();
}

/// A hung capabilities request is given an `AbortSignal` and aborted at the timeout, before the retry after the backoff
/// starts; the retry is aborted the same way, and no third request is made in the session.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle"]
async fn a_hung_capabilities_fetch_is_aborted_at_its_timeout_and_never_overlaps_the_retry() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in_and_open_live(f).await;
            // The tile plays only after the capabilities wait ended (the timeout): it detects instead.
            f.wait_for(&tile_plays()).await.unwrap();
            f.wait_for("window.__wl_caps.length === 1 && window.__wl_caps[0].aborted")
                .await
                .unwrap();
            let first = caps(f).await;
            assert_eq!(
                first,
                json!(r#"[{"signal":true,"aborted":true}]"#),
                "the hung request had no signal or was not aborted"
            );

            // After the backoff the next start asks again; the earlier request is already gone (aborted).
            f.page()
                .evaluate("(() => { window.__wl_skew += 20000; return true; })()")
                .await
                .unwrap();
            restart_tile(f).await;
            f.wait_for("window.__wl_caps.length === 2").await.unwrap();
            f.wait_for("window.__wl_caps[1].aborted").await.unwrap();
            f.wait_for(&tile_plays()).await.unwrap();

            // A third start in the same session past the backoff asks no more (two per session).
            f.page()
                .evaluate("(() => { window.__wl_skew += 20000; return true; })()")
                .await
                .unwrap();
            restart_tile(f).await;
            f.wait_for(&tile_plays()).await.unwrap();
            let n = f.page().evaluate("window.__wl_caps.length").await.unwrap();
            assert_eq!(n, json!(2), "{}", caps(f).await);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
