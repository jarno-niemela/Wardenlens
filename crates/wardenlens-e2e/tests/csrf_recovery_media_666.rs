//! #666: the media `GET`s recover from `403 csrf_failed` once, through the real Leptos bundle in a real Chrome and the real
//! `wardenlens-api` routes. After `wardenlens auth rotate-csrf-key` the server refuses only the media `GET`s (`clip`, `recap`,
//! `live`, `recordings/{id}/file`) with `csrf_failed` (ADR 0009 section 4.3); the page fetches them raw, so before the fix a
//! clip or a tile failed for good. The fake server answers one media request `csrf_failed` once
//! (`World::answer_csrf_failed_once_on`); the page re-fetches the session bootstrap once and repeats the request once, with the
//! CSRF header on all three, and the clip plays / the tile streams as if nothing had happened.
//!
//! Rows: (a) the HTTP stream of a live tile (`player.rs`), (b) a recorded clip (`recorded.rs::fetch_media`); (c) and (d) the
//! same two with the key **really rotated** (`World::rotate_csrf_key`, #672): the real check refuses the old token, so a repeat
//! that carries it fails in the browser; (e) the key rotated before the first tile opens, so the live-capabilities fetch (#570)
//! is the first request the real check refuses (#718).
//!
//! Every wait is a condition on the page. The hang guard starts when the browser permit is taken (ADR 0011 section 4) and is
//! [`GUARD`] (60 s): over seven runs a row (a) or (b) alone took 1.2 to 1.5 s and both in sequence 2.4 to 2.7 s (Chrome launch
//! included); rows (c) and (d) alone took 1.3 to 2.8 s over three runs each, row (e) alone 1.7 to 2.6 s over three runs and
//! the whole file of five rows in sequence 9.5 to 11.8 s over three runs (the last measurements at a load average of 19 on
//! 4 CPUs, above the 4x nproc of TEST-5(b)), so the guard is more than ten times the slowest row, 2.8 s (TEST-5).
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
const CAPABILITIES_PATH: &str = "/api/v1/live/capabilities";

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
    // The server describes the connection the same way (#570): the page reads the capabilities before it decides.
    f.world().describe_connections_as_h2();
    f.page()
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'h2' }] : real(t)); })();" }),
        )
        .await
        .unwrap();
}

/// The page cannot read its protocol (an empty `nextHopProtocol`: alone it would pick the WebSocket) while the server
/// describes the connection as h2 (#570): a tile can then use HTTP only through the capabilities document's
/// `recommended: http` (`plan::pick_transport_with`), so the transport proves that the document arrived.
async fn page_protocol_unknown(f: &Fixture) {
    f.world().describe_connections_as_h2();
    f.page()
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: '' }] : real(t)); })();" }),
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
        let log = asked(f, before, LIVE_PATH);
        assert_eq!(
            log[0],
            (SESSION.to_owned(), false),
            "the page's own bootstrap read, before the tile: {log:?}"
        );
        assert_one_recovery(&log[1..], LIVE_PATH);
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

// ---- #672: the key is rotated for real ---------------------------------------------------------------------------------
//
// Rows (a) and (b) arm one canned `csrf_failed` answer: the repeat succeeds whatever token it carries, so a repeat with the
// token the refused request carried (or any stale one) passes them. In the rows below `World::rotate_csrf_key` really
// changes the key of the router: its own check refuses every token of the old key on a media `GET`, and the bootstrap
// hands out the new key's token. A repeat that carries the old token is refused `csrf_failed` again, which is final, so
// the tile does not play and the clip shows its notice. The page holds the old token because it was loaded before the
// rotation.

/// Loads the settings page (no tile, no clip) as the signed-in user, so the page holds the session's token of the first key.
/// Follows the navigation link to `path` inside the page (no reload: the page keeps what it has read).
async fn click_nav(f: &Fixture, path: &str) {
    f.page()
        .evaluate(&format!(
            "document.querySelector('nav.nav a[href=\"{path}\"]').click()"
        ))
        .await
        .unwrap();
}

async fn load_settings_page(f: &Fixture) {
    f.open("/settings").await.unwrap();
    f.wait_for(&format!("{READY} === 'settings'"))
        .await
        .unwrap();
}

/// (c) The key is rotated while the page is open; the tile that starts afterwards is refused by the real check, re-fetches
/// the bootstrap once and connects again under the new token, and plays over HTTP.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_live_tile_started_after_the_key_rotation_repeats_with_the_new_token_and_plays() {
    run_row(async |f, hub| {
        pretend_http2(f).await;
        sign_in(f).await;
        load_settings_page(f).await;
        // The page asks the server for the live capabilities once, when its first tile starts (#570), through the same client
        // that recovers a `csrf_failed` once. Start a tile before the rotation so that the answer is already in (under the
        // old key) and the tile that starts after the rotation is the first request the new key refuses, which is what this
        // row is about. The tile is left again for the settings page before the key is rotated.
        click_nav(f, "/live").await;
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        f.page()
            .wait_for(&plays(".live-tile[data-camera-id=\"cam-sub\"] video"))
            .await
            .unwrap();
        click_nav(f, "/settings").await;
        f.wait_for(&format!("{READY} === 'settings'"))
            .await
            .unwrap();
        // `plays` keeps what it saw on `window`: forget the first tile, so the wait below is for the tile after the rotation.
        f.page().evaluate("delete window.__plays").await.unwrap();
        let before = f.world().requests().len();
        // The tile before the rotation subscribed once; the one after it must add exactly one (the repeat).
        let subscribed = hub.snapshot().asked("cam-sub", Stream::Sub);
        assert_eq!(subscribed, 1, "the tile before the rotation");
        f.world().rotate_csrf_key();
        f.page()
            .evaluate("document.querySelector('nav.nav a[href=\"/live\"]').click()")
            .await
            .unwrap();
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        let tile = ".live-tile[data-camera-id=\"cam-sub\"]";
        f.page()
            .wait_for(&plays(&format!("{tile} video")))
            .await
            .unwrap();
        assert_eq!(
            f.page()
                .evaluate(&format!(
                    "document.querySelector({tile:?}).dataset.transport"
                ))
                .await
                .unwrap(),
            "http"
        );
        let log = asked(f, before, LIVE_PATH);
        assert_one_recovery(&log, LIVE_PATH);
        // The refused request never reached the hub: one more subscription, made by the repeat.
        let snap = hub.snapshot();
        assert_eq!(
            snap.asked("cam-sub", Stream::Sub),
            subscribed + 1,
            "{snap:?}"
        );
    })
    .await;
}

/// (d) The key is rotated while a clip's page is open: the request for the clip is refused by the real check, the page
/// re-fetches the bootstrap once and asks again under the new token, and plays it with no notice.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_clip_requested_after_the_key_rotation_repeats_with_the_new_token_and_plays() {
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
        f.world().rotate_csrf_key();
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
        let clips = f.world().clip_requests();
        assert_eq!(clips.len(), 2, "{clips:?}");
        assert_eq!(clips[0], clips[1]);
    })
    .await;
}

/// (e) #718: the key is rotated before any tile has opened, so the page's live-capabilities fetch is the **first** request the
/// real check refuses. `SessionClient` recovers it once (one bootstrap re-fetch, one repeat under the new token); the
/// capabilities document then arrives and the tile plays over HTTP.
///
/// The recovery is the `SessionClient` one, not the cache's and not the tile's. A `csrf_failed` is a final failure of the
/// cache for the session it failed under, but the cache asks again as soon as the session token changes, and every csrf
/// recovery (the client's, or the tile's own in `player.rs`) creates a new token. What rules out a tile-side recovery is the
/// single live request (`live == 1`): a tile that recovered would have asked twice. The page's protocol reads as unknown
/// while the server describes h2, so the tile can use HTTP only through the repeated request's document (`recommended:
/// http`): the unknown-protocol transport is what proves the document arrived, where `World::requests_with_csrf` only
/// records the header sent, not that the request was accepted.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_capabilities_fetch_refused_after_the_key_rotation_recovers_once_and_the_tile_plays() {
    run_row(async |f, hub| {
        page_protocol_unknown(f).await;
        sign_in(f).await;
        // No tile has opened: the page holds the first key's token and has never asked for the capabilities.
        load_settings_page(f).await;
        assert_eq!(
            f.world()
                .requests()
                .iter()
                .filter(|r| r.split('?').next() == Some(CAPABILITIES_PATH))
                .count(),
            0,
            "the capabilities were not asked before the rotation"
        );
        let before = f.world().requests().len();
        f.world().rotate_csrf_key();
        click_nav(f, "/live").await;
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        let tile = ".live-tile[data-camera-id=\"cam-sub\"]";
        f.page()
            .wait_for(&plays(&format!("{tile} video")))
            .await
            .unwrap();
        assert_eq!(
            f.page()
                .evaluate(&format!(
                    "document.querySelector({tile:?}).dataset.transport"
                ))
                .await
                .unwrap(),
            "http"
        );
        // The capabilities path: the refused request, the one re-fetch, the one repeat, each with the CSRF header.
        let caps = asked(f, before, CAPABILITIES_PATH);
        assert_one_recovery(&caps, CAPABILITIES_PATH);
        assert_eq!(
            caps.iter().filter(|(p, _)| p == CAPABILITIES_PATH).count(),
            2,
            "the refused request and its one repeat, no third ask (no backoff retry): {caps:?}"
        );
        // The tile's own request went out once, under the new token, and needed no recovery of its own: the bootstrap was
        // fetched exactly once in all since the rotation.
        let live = asked(f, before, LIVE_PATH);
        assert_eq!(
            live.iter().filter(|(p, _)| p == LIVE_PATH).count(),
            1,
            "{live:?}"
        );
        assert_eq!(
            live.iter().filter(|(p, _)| p == SESSION).count(),
            1,
            "one bootstrap re-fetch in all: {live:?}"
        );
        assert!(live.iter().all(|(_, csrf)| *csrf), "{live:?}");
        let snap = hub.snapshot();
        assert_eq!(snap.asked("cam-sub", Stream::Sub), 1, "{snap:?}");
    })
    .await;
}
