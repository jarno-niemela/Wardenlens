//! The Archive page follows its address (task #789, ADR 0010 section 5), through the real Leptos bundle in a real Chrome and
//! the real `wardenlens-api` routes over the fake world. Loopback only, an ephemeral port (never 8080), no sleeps: every wait
//! is a condition on the page, and a listing that must be late is held by a promise the test releases.
//!
//! `cam-a` (the first camera) has no recordings, `cam-b` has one stretch today and `cam-c` has two, so `data-spans` tells whose
//! recordings are drawn.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, Run, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

fn world() -> World {
    let run = |ago_ms| Run {
        ago_ms,
        segments: 30,
    };
    ["cam-a", "cam-b", "cam-c"]
        .into_iter()
        .fold(
            World::new().with_user("viewer-1", Role::Viewer).unwrap(),
            |w, id| w.with_camera(id, &format!("Name {id}")).unwrap(),
        )
        .with_recordings("cam-b", &[run(1_800_000)])
        .unwrap()
        .with_recordings("cam-c", &[run(1_800_000), run(600_000)])
        .unwrap()
}

async fn start() -> Fixture {
    Fixture::start(world(), dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn sign_in(f: &Fixture) {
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
    f.set_view(1280, Theme::Light).await.unwrap();
}

/// A condition: the address is `path`, and the page shows `camera` with its `spans` recorded stretches, in the menu as well.
fn shows(path: &str, camera: &str, spans: u32) -> String {
    format!(
        "location.pathname === '{path}' && {READY} === 'archive' && document.getElementById('archive-page')?.dataset.cameraId === '{camera}' && document.getElementById('archive-camera').value === '{camera}' && document.getElementById('archive-timeline').dataset.recordings === 'ready' && document.getElementById('archive-timeline').dataset.spans === '{spans}'"
    )
}

/// Reloads the document and waits until the new one shows `condition`. The new document's load event is waited for first: an
/// evaluation under way while the old document goes fails.
async fn reload(f: &Fixture, condition: &str) {
    let page = f.page();
    let mut loaded = page.cdp().subscribe("Page.loadEventFired");
    page.evaluate("window.__before = 1").await.unwrap();
    page.send("Page.reload", json!({})).await.unwrap();
    tokio::time::timeout(GUARD, loaded.recv())
        .await
        .unwrap()
        .unwrap();
    f.wait_for(&format!("window.__before === undefined && {condition}"))
        .await
        .unwrap();
}

async fn pick(f: &Fixture, id: &str) {
    eval(
        f,
        &format!("(() => {{ const s = document.getElementById('archive-camera'); s.value = '{id}'; s.dispatchEvent(new Event('change', {{ bubbles: true }})); return true; }})()"),
    )
    .await;
}

async fn step(f: &Fixture, by: i32, condition: &str) {
    eval(
        f,
        &format!("(() => {{ history.go({by}); return true; }})()"),
    )
    .await;
    f.wait_for(condition).await.unwrap();
}

/// The notice about the camera of the address: its text, or `null` while it is hidden.
const NOT_FOUND: &str = "(() => { const n = document.getElementById('archive-camera-notice'); return n.hidden ? null : n.textContent; })()";

/// The cameras the page has asked recordings of.
fn listed(f: &Fixture) -> Vec<String> {
    f.world()
        .requests()
        .into_iter()
        .filter(|r| r.starts_with("/api/v1/recordings?"))
        .filter_map(|r| {
            r.split(['?', '&'])
                .find_map(|p| p.strip_prefix("camera=").map(str::to_owned))
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_direct_load_and_a_reload_show_the_camera_of_the_address() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/archive/cam-b").await.unwrap();
            let shown = shows("/archive/cam-b", "cam-b", 1);
            f.wait_for(&shown).await.unwrap();
            assert_eq!(eval(f, NOT_FOUND).await, Value::Null);
            reload(f, &shown).await;
            // The first camera was never asked for on the way.
            assert_eq!(listed(f), ["cam-b", "cam-b"]);
            // No camera in the address: the first one, with nothing to say about it.
            f.open("/archive").await.unwrap();
            f.wait_for(&shows("/archive", "cam-a", 0)).await.unwrap();
            assert_eq!(eval(f, NOT_FOUND).await, Value::Null);
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A pick replaces the address: a reload keeps the camera, no history entry is added however many cameras are looked at, the
/// day stays, and Back leaves the page at once.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_picked_camera_is_in_the_address_after_a_reload_and_adds_no_history_step() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/recent").await.unwrap();
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/archive']").await;
            f.wait_for(&shows("/archive", "cam-a", 0)).await.unwrap();
            let entries = eval(f, "history.length").await;
            pick(f, "cam-b").await;
            f.wait_for(&shows("/archive/cam-b", "cam-b", 1)).await.unwrap();
            pick(f, "cam-a").await;
            f.wait_for(&shows("/archive/cam-a", "cam-a", 0)).await.unwrap();
            eval(f, "(() => { document.querySelector('.archive-day[data-date=\"2026-01-14\"]').click(); return true; })()").await;
            f.wait_for("document.getElementById('archive-page').dataset.day === '2026-01-14'").await.unwrap();
            pick(f, "cam-c").await;
            f.wait_for(&shows("/archive/cam-c", "cam-c", 0)).await.unwrap();
            assert_eq!(
                eval(f, "document.getElementById('archive-page').dataset.day").await,
                "2026-01-14",
                "the day stays"
            );
            assert_eq!(eval(f, "history.length").await, entries, "a pick adds no entry");
            // The reload starts at today, with the picked camera.
            reload(f, &shows("/archive/cam-c", "cam-c", 2)).await;
            step(f, -1, &format!("location.pathname === '/recent' && {READY} === 'recent'")).await;
            step(f, 1, &shows("/archive/cam-c", "cam-c", 2)).await;
            // A pick does not move the page.
            f.set_view(360, Theme::Light).await.unwrap();
            f.wait_for(&shows("/archive/cam-c", "cam-c", 2)).await.unwrap();
            assert_eq!(eval(f, "(() => { window.scrollTo(0, 40); return window.scrollY; })()").await, 40);
            pick(f, "cam-b").await;
            f.wait_for(&shows("/archive/cam-b", "cam-b", 1)).await.unwrap();
            assert_eq!(eval(f, "window.scrollY").await, 40);
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The day the player was opened from comes back only at the Archive address it was opened from: another one starts at today.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_day_left_for_the_player_comes_back_only_at_its_own_address() {
    const DAY: &str = "document.getElementById('archive-page').dataset.day";
    tokio::time::timeout(GUARD, async {
        // cam-c has a stretch yesterday.
        let world = world()
            .with_recordings("cam-c", &[Run { ago_ms: 25 * 3_600_000, segments: 30 }])
            .unwrap();
        let f = Fixture::start(world, dist::load_default().unwrap()).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            f.open("/archive/cam-b").await.unwrap();
            f.wait_for(&shows("/archive/cam-b", "cam-b", 1)).await.unwrap();
            // Another Archive address after it, reached in the page, with cam-c picked there and yesterday shown.
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/archive']").await;
            f.wait_for(&shows("/archive", "cam-a", 0)).await.unwrap();
            pick(f, "cam-c").await;
            f.wait_for("location.pathname === '/archive/cam-c' && document.getElementById('archive-page').dataset.cameraId === 'cam-c'").await.unwrap();
            let yesterday = format!("{} && {DAY} === '2026-01-14'", shows("/archive/cam-c", "cam-c", 1));
            let play = "#archive-spans li a.archive-play";
            for (back, shown, day) in [
                (-1, shows("/archive/cam-c", "cam-c", 1), "2026-01-14"),
                (-2, shows("/archive/cam-b", "cam-b", 1), "2026-01-15"),
            ] {
                eval(f, "(() => { document.querySelector('.archive-day[data-date=\"2026-01-14\"]').click(); return true; })()").await;
                f.wait_for(&yesterday).await.unwrap();
                eval(f, &format!("(() => {{ document.querySelector('{play}').scrollIntoView(); return true; }})()")).await;
                click(&f.page(), f.browser().layers(), play).await;
                f.wait_for("location.pathname === '/live/cam-c'").await.unwrap();
                step(f, back, &shown).await;
                assert_eq!(eval(f, DAY).await, day, "{back} back");
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The navigation's Archive link is the address without a camera, and Back from it is the camera that was shown.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_archive_link_of_the_navigation_and_back_follow_the_address() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/archive/cam-b").await.unwrap();
            f.wait_for(&shows("/archive/cam-b", "cam-b", 1))
                .await
                .unwrap();
            pick(f, "cam-c").await;
            f.wait_for(&shows("/archive/cam-c", "cam-c", 2))
                .await
                .unwrap();
            click(
                &f.page(),
                f.browser().layers(),
                "nav.nav a[href='/archive']",
            )
            .await;
            f.wait_for(&shows("/archive", "cam-a", 0)).await.unwrap();
            step(f, -1, &shows("/archive/cam-c", "cam-c", 2)).await;
            step(f, 1, &shows("/archive", "cam-a", 0)).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// An address that names no camera of the list opens the first one and says so. What it names is never asked for, and is shown
/// only when it is a well-formed id. The notice survives a reload and goes when a camera is picked.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_unknown_camera_is_said_and_never_asked_for() {
    let longest = "x".repeat(64);
    let named = |id: &str| format!("Camera not found: {id}. Showing Name cam-a instead.");
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            for (path, text) in [
                ("cam-gone", named("cam-gone")),
                ("CAM-B", named("CAM-B")),
                (longest.as_str(), named(&longest)),
                (
                    "cam-b/2026-01-14",
                    "Camera not found: the address does not name one. Showing Name cam-a instead."
                        .to_owned(),
                ),
            ] {
                let path = format!("/archive/{path}");
                f.open(&path).await.unwrap();
                let shown = shows(&path, "cam-a", 0);
                f.wait_for(&shown).await.unwrap();
                assert_eq!(eval(f, NOT_FOUND).await, text.as_str(), "{path}");
                reload(f, &shown).await;
                assert_eq!(eval(f, NOT_FOUND).await, text.as_str(), "{path} reloaded");
            }
            let asked = listed(f);
            assert!(asked.iter().all(|c| c == "cam-a"), "{asked:?}");
            // The longest id fits the narrowest window.
            f.open(&format!("/archive/{longest}")).await.unwrap();
            f.set_view(360, Theme::Light).await.unwrap();
            f.wait_for(&shows(&format!("/archive/{longest}"), "cam-a", 0))
                .await
                .unwrap();
            assert_eq!(
                eval(f, "document.documentElement.scrollWidth > innerWidth").await,
                false
            );
            pick(f, "cam-b").await;
            f.wait_for(&shows("/archive/cam-b", "cam-b", 1))
                .await
                .unwrap();
            assert_eq!(eval(f, NOT_FOUND).await, Value::Null);
            assert!(
                f.world().requests().iter().all(|r| !(r.starts_with("/api/")
                    && (r.contains("cam-gone") || r.contains("CAM-B") || r.contains(&longest)))),
                "an unknown id went into a request"
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// An escape is no part of a camera id (ADR 0010 section 5), however it got into the address: it is never decoded into one.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_escaped_id_is_not_decoded_into_a_camera() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/archive/cam-b").await.unwrap();
            f.wait_for(&shows("/archive/cam-b", "cam-b", 1)).await.unwrap();
            for id in ["cam%2Dc", "cam%252Dc", "%3Cb%3E"] {
                eval(f, &format!("(() => {{ history.pushState(null, '', '/archive/{id}'); window.dispatchEvent(new PopStateEvent('popstate')); return true; }})()")).await;
                f.wait_for("document.querySelector('#main h1')?.textContent === 'Page not found' && !document.getElementById('archive-page')")
                    .await
                    .unwrap();
                step(f, -1, &shows("/archive/cam-b", "cam-b", 1)).await;
            }
            assert!(listed(f).iter().all(|c| c == "cam-b"));
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The listing of the previous address answers after the address has changed: it is not drawn for the new camera.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_late_listing_of_the_previous_address_is_not_drawn() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/archive/cam-b").await.unwrap();
            f.wait_for(&shows("/archive/cam-b", "cam-b", 1)).await.unwrap();
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/archive']").await;
            f.wait_for(&shows("/archive", "cam-a", 0)).await.unwrap();
            eval(f, "(() => { const real = window.fetch.bind(window); window.__held = []; window.__done = 0; window.fetch = (u, i) => { const url = String(u?.url ?? u); if (url.includes('/recordings') && url.includes('camera=cam-b')) { return new Promise((res, rej) => window.__held.push(() => real(u, i).then((r) => { res(r); window.__done += 1; }, rej))); } return real(u, i); }; return true; })()").await;
            // Back to cam-b, whose listing is held; then on to the address of the first camera.
            step(f, -1, "location.pathname === '/archive/cam-b' && document.getElementById('archive-page').dataset.cameraId === 'cam-b' && window.__held.length === 1").await;
            step(f, 1, &shows("/archive", "cam-a", 0)).await;
            eval(f, "(() => { window.__held[0](); return true; })()").await;
            f.wait_for("window.__done === 1").await.unwrap();
            f.page()
                .evaluate_awaited("(async () => { for (let i = 0; i < 10; i++) await new Promise((r) => requestAnimationFrame(r)); return true; })()")
                .await
                .unwrap();
            assert_eq!(
                eval(f, &shows("/archive", "cam-a", 0)).await,
                true,
                "cam-b's stretch was drawn for cam-a"
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// Opening the player leaves the Archive page: the page does not take the player's address for one of its own and ask for the
/// first camera's recordings on the way out.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn leaving_for_the_player_asks_for_no_other_camera() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/archive/cam-c").await.unwrap();
            f.wait_for(&shows("/archive/cam-c", "cam-c", 2)).await.unwrap();
            let play = "#archive-spans li a.archive-play";
            eval(f, &format!("(() => {{ document.querySelector('{play}').scrollIntoView(); return true; }})()")).await;
            click(&f.page(), f.browser().layers(), play).await;
            f.wait_for("location.pathname === '/live/cam-c' && document.getElementById('live-full')?.dataset.view === 'recorded'")
                .await
                .unwrap();
            step(f, -1, &shows("/archive/cam-c", "cam-c", 2)).await;
            let asked = listed(f);
            assert!(asked.iter().all(|c| c == "cam-c"), "{asked:?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
