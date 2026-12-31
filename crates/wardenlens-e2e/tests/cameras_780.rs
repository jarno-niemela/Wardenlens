//! The Cameras page (task #780), through the real Leptos bundle in a real Chrome and the real `wardenlens-api` camera routes
//! over the fake world. Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a bounded condition on the page,
//! and the page's clock is frozen at the world's start (2026-01-15T12:00:00Z), so every time on it is exact.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::camera::{LastFailure, LinkState, LinkStatus};
use wardenlens_core::connection::FailureKind;
use wardenlens_core::live::ClientClass;
use wardenlens_core::time::Timestamp;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Run, START_UNIX_MS, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const ROUTE: &str = "/api/v1/cameras";
const MIN: i64 = 60_000;
/// The host `World` gives every camera: the text the page must never hold.
const HOST: &str = "192.0.2.10";

fn link(state: LinkState, minutes_ago: i64) -> LinkStatus {
    let since =
        Timestamp::from_unix_millis(START_UNIX_MS.saturating_sub(minutes_ago.saturating_mul(MIN)));
    LinkStatus {
        state,
        since,
        last_failure: matches!(state, LinkState::Degraded(_)).then_some(LastFailure {
            kind: FailureKind::Auth,
            at: since,
        }),
        attempts: 0,
    }
}

/// No camera.
fn empty_world() -> World {
    World::new().with_user("viewer-1", Role::Viewer).unwrap()
}

/// Four cameras, not in the order of their ids or names: one streams and has an event source, one is degraded, one has no
/// connection, one waits to retry and has a long name.
fn world() -> World {
    empty_world()
        .with_camera_and_sub("cam-d", "Front door")
        .unwrap()
        .with_event_source("cam-d")
        .unwrap()
        .with_link("cam-d", link(LinkState::Streaming, 180))
        .unwrap()
        .with_camera("cam-b", "Garage")
        .unwrap()
        .with_link("cam-b", link(LinkState::Degraded(FailureKind::Auth), 5))
        .unwrap()
        .with_camera("cam-c", "Attic")
        .unwrap()
        .with_camera_and_sub("cam-a", "Garden path behind the workshop, facing the gate")
        .unwrap()
        .with_link("cam-a", link(LinkState::Backoff, 0))
        .unwrap()
}

async fn start(world: World) -> Fixture {
    Fixture::start(world, dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn ready(f: &Fixture, route: &str) {
    f.wait_for(&format!("{READY} === '{route}'")).await.unwrap();
}

/// Signs in through the real login route (the browser keeps the cookie).
async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    ready(f, "login").await;
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

async fn open_cameras(f: &Fixture) {
    sign_in(f).await;
    f.open("/cameras").await.unwrap();
    ready(f, "cameras").await;
}

/// What each card shows, in the page's order.
const CARDS: &str = "[...document.querySelectorAll('#cameras-list > li')].map((c) => ({ id: c.dataset.cameraId, name: c.querySelector('h2').textContent, facts: [...c.querySelectorAll('dd')].map((d) => d.textContent), noEvents: c.querySelector('[data-hook=\"camera-no-events\"]')?.textContent ?? null }))";

/// Each camera of the list is one card in the API's order with its facts; only the one with an event source has no label.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn every_camera_is_listed_in_the_apis_order_with_its_facts() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_cameras(f).await;
            let label = "No motion events yet: Wardenlens has no event driver for this model.";
            let model = "acme/synthetic-1";
            assert_eq!(
                eval(f, CARDS).await,
                json!([
                    { "id": "cam-d", "name": "Front door", "noEvents": null, "facts": [model, "Main and sub", "Streaming", "2026-01-15 09:00:00 UTC (3 h)"] },
                    { "id": "cam-b", "name": "Garage", "noEvents": label, "facts": [model, "Main only", "Degraded: Authentication failed", "2026-01-15 11:55:00 UTC (5 min)"] },
                    { "id": "cam-c", "name": "Attic", "noEvents": label, "facts": [model, "Main only", "Not known: the server reports no connection yet"] },
                    { "id": "cam-a", "name": "Garden path behind the workshop, facing the gate", "noEvents": label, "facts": [model, "Main and sub", "Waiting to retry", "2026-01-15 12:00:00 UTC (under a minute)"] },
                ])
            );
            assert_eq!(
                eval(f, "document.getElementById('cameras-as-of').textContent").await,
                "As of 2026-01-15 12:00:00 UTC. Reload the page to update."
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn no_camera_shows_the_empty_state_and_the_command_that_adds_one() {
    tokio::time::timeout(GUARD, async {
        let f = start(empty_world()).await;
        f.run(async |f| {
            open_cameras(f).await;
            assert_eq!(
                eval(f, "(() => { const n = document.getElementById('cameras-notice'); return [n.hidden, n.dataset.notice, n.textContent, document.getElementById('cameras-add-command').textContent, document.getElementById('cameras-list') === null]; })()").await,
                json!([false, "empty", "No cameras to show", "wardenlens camera add --id <id> --host <address> --model <vendor>/<model> --username <user>", true])
            );
            // The list is what the service set up when it started: the page says so, names the restart and claims no more.
            assert_eq!(
                eval(f, "[...document.querySelectorAll('#cameras-page .cameras-add')].map((p) => p.textContent)").await,
                json!([
                    "The service reads its cameras when it starts. A camera added since then, or one that could not be set up at the start, is not in this list; the service log names the ones left out.",
                    "Add one on the server with wardenlens camera add --id <id> --host <address> --model <vendor>/<model> --username <user>, then restart the service and reload this page."
                ])
            );
            assert_eq!(
                eval(f, "/configured/i.test(document.getElementById('cameras-page').textContent)").await,
                false
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_401_on_the_list_ends_the_session_and_keeps_the_way_back() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            f.world().answer_401_on(ROUTE);
            f.open("/cameras").await.unwrap();
            ready(f, "login").await;
            assert_eq!(
                eval(f, "location.pathname + location.search").await,
                "/login?next=%2Fcameras"
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_failed_list_says_so_and_a_retry_shows_the_cameras() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            f.world().answer_503_on(ROUTE);
            open_cameras(f).await;
            assert_eq!(
                eval(f, "(() => { const n = document.getElementById('cameras-notice'); return [n.hidden, n.dataset.notice, n.textContent, document.getElementById('cameras-list') === null]; })()").await,
                json!([false, "error", "Could not read the cameras.", true])
            );
            f.world().stop_answering_503_on(ROUTE);
            click(&f.page(), f.browser().layers(), "#cameras-retry").await;
            f.wait_for("document.querySelectorAll('#cameras-list > li').length === 4")
                .await
                .unwrap();
            assert_eq!(
                eval(f, "[document.getElementById('cameras-notice').hidden, document.getElementById('cameras-retry') === null]").await,
                json!([true, true])
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The links of a camera that is not the first of the list open that camera. The way back from the player to an Archive page
/// that showed another camera does not override the link (`ArchiveMemory`).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_links_open_that_cameras_live_view_and_archive() {
    let card = |id: &str, hook: &str| format!("li[data-camera-id=\"{id}\"] [data-hook=\"{hook}\"]");
    let archive_shows = |id: &str| {
        format!(
            "{READY} === 'archive' && document.getElementById('archive-page')?.dataset.cameraId === '{id}'"
        )
    };
    tokio::time::timeout(GUARD, async {
        let world = world()
            .with_recordings("cam-b", &[Run { ago_ms: 30 * MIN, segments: 30 }])
            .unwrap();
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world, dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            let page = f.page();
            let layers = f.browser().layers();
            open_cameras(f).await;
            // Every card is inside the window at this width: a click goes to a point of the window.
            f.set_view(1280, Theme::Light).await.unwrap();
            click(&page, layers, &card("cam-c", "camera-live")).await;
            f.wait_for("location.pathname === '/live/cam-c' && document.getElementById('live-full')?.dataset.cameraId === 'cam-c'")
                .await
                .unwrap();
            // A fresh visit, then the Archive of a camera that is not the first.
            f.open("/cameras").await.unwrap();
            ready(f, "cameras").await;
            click(&page, layers, &card("cam-b", "camera-archive")).await;
            f.wait_for(&archive_shows("cam-b")).await.unwrap();
            assert_eq!(eval(f, "location.pathname").await, "/archive/cam-b");
            // Play a recording of it, step back over the Archive page to the Cameras page, and follow another camera's link.
            // The listing answers after the page has chosen its camera.
            f.wait_for("!!document.querySelector('#archive-spans li a.archive-play')")
                .await
                .unwrap();
            eval(f, "(() => { document.querySelector('#archive-spans li a.archive-play').scrollIntoView(); return true; })()").await;
            click(&page, layers, "#archive-spans li a.archive-play").await;
            f.wait_for("location.pathname === '/live/cam-b' && location.search.startsWith('?t=')")
                .await
                .unwrap();
            eval(f, "(() => { history.go(-2); return true; })()").await;
            f.wait_for(&format!("location.pathname === '/cameras' && {READY} === 'cameras'"))
                .await
                .unwrap();
            click(&page, layers, &card("cam-a", "camera-archive")).await;
            f.wait_for(&archive_shows("cam-a")).await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The API gives the page the camera's host; the document, its attributes and the console never hold it.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_host_is_never_in_the_document_or_the_console() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/settings").await.unwrap();
            ready(f, "settings").await;
            // The console is watched from before the page mounts: the navigation below stays in this document.
            eval(f, "(() => { window.__log = []; for (const k of ['log', 'info', 'warn', 'error', 'debug']) { const real = console[k]; console[k] = (...a) => { window.__log.push(a.map(String).join(' ')); real.apply(console, a); }; } return true; })()").await;
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/cameras']").await;
            f.wait_for("document.querySelectorAll('#cameras-list > li').length === 4")
                .await
                .unwrap();
            let served = f
                .page()
                .evaluate_awaited(&format!("fetch('{ROUTE}').then((r) => r.text())"))
                .await
                .unwrap();
            assert!(served.as_str().unwrap().contains(HOST), "the sentinel is served");
            let held = eval(f, "document.documentElement.outerHTML + JSON.stringify(window.__log)").await;
            let held = held.as_str().unwrap();
            assert!(held.contains("Front door"), "the cards are in what is searched");
            assert!(!held.contains(HOST), "the host is on the page");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_cameras_page_matches_its_ten_baselines() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_cameras(f).await;
            let baselines = f.baselines().unwrap();
            f.matrix("cameras", &baselines, async |f, width, _theme| {
                // Read from the DOM so a baseline blessed with the wrong layout cannot pass quietly: no sideways overflow, every
                // card inside the window, and every link tall enough to touch.
                let layout = f
                    .page()
                    .evaluate("(() => { const w = innerWidth; const cards = [...document.querySelectorAll('.camera-card')]; const links = [...document.querySelectorAll('.camera-links a')]; const inside = (e) => { const r = e.getBoundingClientRect(); return r.left >= -0.5 && r.right <= w + 0.5; }; return { width: w, overflow: document.documentElement.scrollWidth > w, cards: cards.filter(inside).length, links: links.filter((l) => inside(l) && l.getBoundingClientRect().height >= 44).length }; })()")
                    .await?;
                assert_eq!(
                    layout,
                    json!({ "width": width, "overflow": false, "cards": 4, "links": 12 }),
                    "the Cameras page at {width} px"
                );
                Ok(())
            })
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
