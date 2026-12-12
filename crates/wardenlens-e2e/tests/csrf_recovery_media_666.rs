//! #666: the media `GET`s recover from `403 csrf_failed` once, through the real Leptos bundle in a real Chrome and the real
//! `wardenlens-api` routes. After `wardenlens auth rotate-csrf-key` the server refuses only the media `GET`s (`clip`, `recap`,
//! `live`, `recordings/{id}/file`) with `csrf_failed` (ADR 0009 section 4.3); the page fetches them raw, so before the fix a
//! clip or a tile failed for good. The fake server answers one media request `csrf_failed` once
//! (`World::answer_csrf_failed_once_on`); the page re-fetches the session bootstrap once and repeats the request once, with the
//! CSRF header on all three, and the clip plays / the tile streams as if nothing had happened.
//!
//! Rows: (a) the HTTP stream of a live tile (`player.rs`), (b) a recorded clip (`recorded.rs::fetch_media`).
//!
//! Every wait is a condition on the page. The hang guard starts when the browser permit is taken (ADR 0011 section 4) and is
//! [`GUARD`] (60 s): over seven runs a row alone took 1.2 to 1.5 s and both in sequence 2.4 to 2.7 s (Chrome launch included),
//! so the guard is more than ten times the slowest (TEST-5).
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::live::{ClientClass, Stream};
use wardenlens_core::user::Role;
use wardenlens_e2e::{BrowserPermit, Fixture, LiveHub, Run, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const SESSION: &str = "/api/v1/session";
const LIVE_PATH: &str = "/api/v1/cameras/cam-sub/live";
const CLIP_PATH: &str = "/api/v1/cameras/cam-sub/clip";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_recordings(
            "cam-sub",
            &[Run {
                ago_ms: 1_800_000,
                segments: 30,
            }],
        )
        .unwrap()
}

/// Takes the permit, then starts `body`'s guard (ADR 0011 section 4), launches the fixture over `world()` and runs `body`.
async fn run_row(body: impl AsyncFnOnce(&Fixture, &LiveHub)) {
    let permit = BrowserPermit::acquire().await.unwrap();
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f =
            Fixture::start_live_with_permit(permit, world(), dist::load_default().unwrap(), live)
                .await
                .unwrap();
        f.run(async |f| body(f, &hub).await).await.unwrap();
    })
    .await
    .expect("the test hung");
}

/// Makes the page believe its connection is HTTP/2, so that a local client's tiles use the HTTP transport
/// (`live_305::pretend_http2`).
async fn pretend_http2(f: &Fixture) {
    f.page()
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'h2' }] : real(t)); })();" }),
        )
        .await
        .unwrap();
}

/// Signs in through the real login route from the page's own origin; the browser keeps the cookie.
async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('{SESSION}', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

/// A condition that latches what a `<video>` did and is true once it has been at `readyState >= 2` and its `currentTime`
/// has advanced **by playing** (`live_305::plays`).
fn plays(selector: &str) -> String {
    format!(
        r"(() => {{
  const v = document.querySelector({selector:?});
  if (!v) return false;
  const all = (window.__plays ??= {{}});
  const st = (all[{selector:?}] ??= {{ last: null, advanced: false, maxReady: 0, hooked: false }});
  if (!st.hooked) {{
    st.hooked = true;
    v.addEventListener('seeking', () => {{ st.last = null; }});
    v.addEventListener('seeked', () => {{ st.last = null; }});
  }}
  st.maxReady = Math.max(st.maxReady, v.readyState);
  if (v.readyState >= 2 && !v.seeking && !v.paused) {{
    if (st.last === null) st.last = v.currentTime;
    else if (v.currentTime > st.last + 0.02) st.advanced = true;
  }}
  return st.maxReady >= 2 && st.advanced;
}})()"
    )
}

/// The requests since `from` for `path` or the session bootstrap, as `(path, carried the CSRF header)`.
fn asked(f: &Fixture, from: usize, path: &str) -> Vec<(String, bool)> {
    f.world().requests_with_csrf()[from..]
        .iter()
        .map(|(r, csrf)| (r.split('?').next().unwrap_or("").to_owned(), *csrf))
        .filter(|(p, _)| p == path || p == SESSION)
        .collect()
}

/// Asserts the log starts with the request refused, the one bootstrap re-fetch and the one repeat, each with the CSRF header,
/// and that no second re-fetch follows.
fn assert_one_recovery(log: &[(String, bool)], path: &str) {
    let want = [
        (path.to_owned(), true),
        (SESSION.to_owned(), true),
        (path.to_owned(), true),
    ];
    assert!(
        log.starts_with(&want),
        "the refused request, the one re-fetch, the one repeat, each with the CSRF header: {log:?}"
    );
    assert!(
        log[want.len()..].iter().all(|(p, _)| p != SESSION),
        "no second bootstrap re-fetch: {log:?}"
    );
}

/// (a) The HTTP stream of a live tile is refused `csrf_failed` once: the tile re-fetches the bootstrap once, connects
/// again with the CSRF header, and plays over HTTP.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_live_tile_refused_csrf_failed_once_recovers_and_plays() {
    run_row(async |f, hub| {
        pretend_http2(f).await;
        sign_in(f).await;
        let before = f.world().requests().len();
        f.world().answer_csrf_failed_once_on(LIVE_PATH);
        f.open("/live").await.unwrap();
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        let video = ".live-tile[data-camera-id=\"cam-sub\"] video";
        f.page().wait_for(&plays(video)).await.unwrap();
        let tile = ".live-tile[data-camera-id=\"cam-sub\"]";
        assert_eq!(
            f.page()
                .evaluate(&format!(
                    "document.querySelector({tile:?}).dataset.transport"
                ))
                .await
                .unwrap(),
            "http"
        );
        assert_one_recovery(&asked(f, before, LIVE_PATH)[1..], LIVE_PATH);
        // The refused request never reached the hub: one subscription, made by the repeat.
        let snap = hub.snapshot();
        assert_eq!(snap.asked("cam-sub", Stream::Sub), 1, "{snap:?}");
    })
    .await;
}

/// (b) A recorded clip is refused `csrf_failed` once: the page re-fetches the bootstrap once, asks for the same clip again with
/// the CSRF header, and plays it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_clip_refused_csrf_failed_once_recovers_and_plays() {
    run_row(async |f, _hub| {
        sign_in(f).await;
        f.open("/live/cam-sub").await.unwrap();
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        f.wait_for("document.querySelector('#live-timeline')?.dataset.recordings === 'ready'")
            .await
            .unwrap();
        f.set_view(1280, Theme::Light).await.unwrap();
        let page = f.page();
        let before = f.world().requests().len();
        f.world().answer_csrf_failed_once_on(CLIP_PATH);
        click(&page, f.browser().layers(), ".timeline-span").await;
        page.wait_for("document.querySelector('#live-full').dataset.view === 'recorded'")
            .await
            .unwrap();
        page.wait_for(&plays("#live-full-video")).await.unwrap();
        assert_eq!(
            page.evaluate("document.querySelector('#live-playback').dataset.clipState")
                .await
                .unwrap(),
            "none",
            "no notice"
        );
        assert_one_recovery(&asked(f, before, CLIP_PATH), CLIP_PATH);
        // The repeat asks for the same clip.
        let clips = f.world().clip_requests();
        assert_eq!(clips.len(), 2, "{clips:?}");
        assert_eq!(clips[0], clips[1]);
    })
    .await;
}
