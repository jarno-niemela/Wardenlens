//! Adversary round 1 for #718: row (e) of `csrf_recovery_media_666.rs` (the capabilities fetch is the first request the
//! rotated key refuses). Row (e) once pretended `h2` in the page, so a tile picked HTTP whether or not the capabilities
//! document arrived; the rows here read the page's protocol as **unknown** (an empty `nextHopProtocol`) while the server
//! describes h2, so a tile uses HTTP only through the server's `recommended: http` (`plan::pick_transport_with`): the
//! transport proves that the repeated capabilities request was answered with the document.
//!
//! The first row is row (e) with two tiles and the recap-window ask sharing one in-flight fetch. The second is the negative
//! control: two canned `csrf_failed` answers on the capabilities path (the repeat refused too) leave the request log of a
//! recovery intact, but the transport becomes `ws`, so the discriminator works.
//!
//! Every wait is a condition on the page. Hang guard: [`GUARD`] (60 s, ADR 0011 section 4, as the file under attack).
//! Needs a Chrome and the built bundle, so every test is `#[ignore]`d.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::{ClientClass, Stream};
use wardenlens_core::user::Role;
use wardenlens_e2e::{BrowserPermit, Fixture, LiveHub, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const SESSION: &str = "/api/v1/session";
const CAPABILITIES_PATH: &str = "/api/v1/live/capabilities";

fn live_path(camera: &str) -> String {
    format!("/api/v1/cameras/{camera}/live")
}

fn tile(camera: &str) -> String {
    format!(".live-tile[data-camera-id=\"{camera}\"]")
}

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera_and_sub("cam-two", "Back door")
        .unwrap()
}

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

/// The page cannot read its protocol (unknown: alone it picks the WebSocket); the server describes h2 and recommends http.
async fn page_protocol(f: &Fixture, next_hop: &str) {
    f.world().describe_connections_as_h2();
    let source = format!(
        "(() => {{ const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{{ nextHopProtocol: {next_hop:?} }}] : real(t)); }})();"
    );
    f.page()
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
        )
        .await
        .unwrap();
}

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

async fn load_settings_then_rotate_and_go_live(f: &Fixture, rotate: bool) -> usize {
    f.open("/settings").await.unwrap();
    f.wait_for(&format!("{READY} === 'settings'"))
        .await
        .unwrap();
    let before = f.world().requests().len();
    if rotate {
        f.world().rotate_csrf_key();
    }
    f.page()
        .evaluate("document.querySelector('nav.nav a[href=\"/live\"]').click()")
        .await
        .unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    before
}

fn plays(selector: &str) -> String {
    format!(
        r"(() => {{
  const v = document.querySelector({selector:?});
  if (!v) return false;
  const all = (window.__plays ??= {{}});
  const st = (all[{selector:?}] ??= {{ last: null, advanced: false, maxReady: 0 }});
  st.maxReady = Math.max(st.maxReady, v.readyState);
  if (v.readyState >= 2 && !v.seeking && !v.paused) {{
    if (st.last === null) st.last = v.currentTime;
    else if (v.currentTime > st.last + 0.02) st.advanced = true;
  }}
  return st.maxReady >= 2 && st.advanced;
}})()"
    )
}

/// The requests since `from` for one of `paths` or the bootstrap, as `(path, carried the CSRF header)`.
fn asked(f: &Fixture, from: usize, paths: &[&str]) -> Vec<(String, bool)> {
    f.world().requests_with_csrf()[from..]
        .iter()
        .map(|(r, csrf)| (r.split('?').next().unwrap_or("").to_owned(), *csrf))
        .filter(|(p, _)| p == SESSION || paths.contains(&p.as_str()))
        .collect()
}

async fn transport_of(f: &Fixture, camera: &str) -> String {
    let t = tile(camera);
    f.wait_for(&format!(
        "(document.querySelector({t:?})?.dataset.transport ?? '') !== ''"
    ))
    .await
    .unwrap();
    f.page()
        .evaluate(&format!("document.querySelector({t:?}).dataset.transport"))
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// Row (e) strengthened: the key is rotated before any tile opens, the capabilities fetch is refused, recovered once by
/// `SessionClient`, and the **document of the repeat** decides the transport of both tiles (unknown page protocol: only
/// the server's `recommended: http` makes them HTTP). Two tiles and the recap-window ask share the one in-flight fetch,
/// so exactly one recovery happens in all.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_rotation_the_recovered_capabilities_document_decides_the_transport_of_every_tile() {
    run_row(async |f, hub| {
        page_protocol(f, "").await;
        sign_in(f).await;
        let before = load_settings_then_rotate_and_go_live(f, true).await;
        for camera in ["cam-sub", "cam-two"] {
            f.page()
                .wait_for(&plays(&format!("{} video", tile(camera))))
                .await
                .unwrap();
            assert_eq!(
                transport_of(f, camera).await,
                "http",
                "{camera}: only the recovered document's `recommended: http` makes a tile of a page with an unknown protocol use HTTP"
            );
        }
        let a = live_path("cam-sub");
        let b = live_path("cam-two");
        let log = asked(f, before, &[CAPABILITIES_PATH, &a, &b]);
        let caps: Vec<_> = log
            .iter()
            .filter(|(p, _)| p == CAPABILITIES_PATH || p == SESSION)
            .cloned()
            .collect();
        assert_eq!(
            caps,
            vec![
                (CAPABILITIES_PATH.to_owned(), true),
                (SESSION.to_owned(), true),
                (CAPABILITIES_PATH.to_owned(), true),
            ],
            "refused, one re-fetch, one repeat, nothing else: {log:?}"
        );
        // No tile request went out before the capabilities had settled (the refused request was the first CSRF one).
        let first_live = log.iter().position(|(p, _)| p == &a || p == &b).unwrap();
        assert!(first_live > 2, "a tile asked before the capabilities recovered: {log:?}");
        assert_eq!(log.iter().filter(|(p, _)| p == &a).count(), 1, "{log:?}");
        assert_eq!(log.iter().filter(|(p, _)| p == &b).count(), 1, "{log:?}");
        assert!(log.iter().all(|(_, csrf)| *csrf), "{log:?}");
        let snap = hub.snapshot();
        assert_eq!(snap.asked("cam-sub", Stream::Sub), 1, "{snap:?}");
        assert_eq!(snap.asked("cam-two", Stream::Sub), 1, "{snap:?}");
    })
    .await;
}

/// Negative control: no rotation, but the capabilities path is answered `csrf_failed` twice (the repeat refused as well: what
/// a repeat under the stale token would get from the rotated key). The request log still has the shape of a recovery
/// (refused, bootstrap, repeat), but no document arrived, so a page of unknown protocol uses the WebSocket.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_capabilities_repeat_refused_again_leaves_a_page_of_unknown_protocol_on_the_websocket() {
    run_row(async |f, _hub| {
        page_protocol(f, "").await;
        sign_in(f).await;
        f.world().answer_csrf_failed_once_on(CAPABILITIES_PATH);
        f.world().answer_csrf_failed_once_on(CAPABILITIES_PATH);
        let before = load_settings_then_rotate_and_go_live(f, false).await;
        f.page()
            .wait_for(&plays(&format!("{} video", tile("cam-sub"))))
            .await
            .unwrap();
        assert_eq!(transport_of(f, "cam-sub").await, "ws");
        let caps = asked(f, before, &[CAPABILITIES_PATH]);
        assert!(
            caps.starts_with(&[
                (CAPABILITIES_PATH.to_owned(), true),
                (SESSION.to_owned(), true),
                (CAPABILITIES_PATH.to_owned(), true),
            ]),
            "{caps:?}"
        );
        assert_eq!(
            caps.iter().filter(|(p, _)| p == CAPABILITIES_PATH).count(),
            2,
            "{caps:?}"
        );
    })
    .await;
}
