//! Adversary round 1 for #617: the paged motion listing and `data-recap` through the real Leptos bundle in a real Chrome, the
//! real `wardenlens-api` events list (whose cursor is bound to the filter it was issued for, as the index's is) and the fake world.
//! Loopback only, an ephemeral port, no sleeps: every wait is a condition on the page.
//!
//! The harness freezes the page's `Date` (ADR 0011 section 4), so between two pages of one listing no time passes in a test,
//! while in a real browser `Date.now()` moves on during every round trip. [`TIME_PASSES`] puts that back, deterministically:
//! each answer of the events list moves the page's clock on by one millisecond (through the harness clock's own setter), the
//! least a real round trip takes.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, START_UNIX_MS, Session, Theme, World, dist, password,
};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('live-page')";
const MIN: i64 = 60_000;
const T0: i64 = START_UNIX_MS;

/// Registered on every new document after the harness clock: every answer of `/api/v1/events?` moves the page's frozen clock
/// on by 1 ms before the page reads it, as a real round trip does. `window.__ev` records each answer's status.
const TIME_PASSES: &str = "(() => { const SET = Symbol.for('wardenlens.clock.set'); window.__ev = []; const f = window.fetch.bind(window); window.fetch = (...a) => { const p = f(...a); if (!String(a[0]).includes('/api/v1/events?')) return p; return p.then((r) => { window.__ev.push(r.status); const set = globalThis[SET]; if (typeof set === 'function') set(Date.now() + 1); return r; }); }; })();";

fn seed(id: u64, camera: &'static str, start: i64, end: Option<i64>) -> EventSeed<'static> {
    EventSeed {
        id,
        camera,
        kind: "motion",
        started_at_ms: start,
        ended_at_ms: end,
    }
}

async fn start(world: World) -> (Fixture, LiveHub) {
    let hub = LiveHub::new().unwrap();
    let ui = dist::load_default().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    let f = Fixture::start_live(world, ui, live).await.unwrap();
    (f, hub)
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
}

async fn open_live(f: &Fixture) {
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'"))
        .await
        .unwrap();
}

fn tile_attr(camera: &str, name: &str) -> String {
    format!("document.querySelector('.live-tile[data-camera-id=\"{camera}\"]')?.dataset.{name}")
}

async fn attr(page: &Session, camera: &str, name: &str) -> String {
    page.evaluate(&format!("String({})", tile_attr(camera, name)))
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// 100 events of `cam-sub` that all started after `cam-main`'s one event, so the listing (newest start first, 100 a page) brings
/// `cam-main` on its second page only. `cam-main`'s event closed 8 minutes ago: inside the default 10-minute window.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "a seed over 100 small synthetic offsets; nothing near an overflow"
)]
fn two_page_world() -> World {
    let mut world = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        .with_event(&seed(1, "cam-main", T0 - 9 * MIN, Some(T0 - 8 * MIN)))
        .unwrap();
    for i in 0..100_u64 {
        let start = T0 - 8 * MIN + i64::try_from(i).unwrap() * 1_000;
        world = world
            .with_event(&seed(10 + i, "cam-sub", start, Some(start + 500)))
            .unwrap();
    }
    world
}

/// The listing follows the cursor (#617 criterion 3). The server binds a cursor to the filter of the page that issued it, `from`
/// included (`wardenlens-index` `list_events`: `CursorFault::WrongFilter`), so the second page must repeat the first page's
/// `from`. The page computes `from` again from `now_ms()` for every page (`live.rs` `list_motion`), so as soon as a millisecond
/// has passed since the first page the second is a `400`, the read ends after one page, and a camera whose events are on the
/// second page loads as idle: exactly what the criterion says must not happen.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_second_page_of_the_listing_repeats_the_first_pages_from_when_time_passes() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(two_page_world()).await;
        f.run(async |f| {
            f.page()
                .send(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": TIME_PASSES }),
                )
                .await
                .unwrap();
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            let queries = f.world().event_queries();
            assert!(queries.len() >= 2, "the listing read one page only: {queries:?}");
            assert!(queries[1].cursor.is_some(), "{queries:?}");
            assert_eq!(
                queries[1].from, queries[0].from,
                "the second page must repeat the first page's `from` (the cursor is bound to it); answers: {}",
                page.evaluate("JSON.stringify(window.__ev)").await.unwrap()
            );
            assert_eq!(attr(&page, "cam-sub", "motion").await, "recent");
            assert_eq!(
                attr(&page, "cam-main", "motion").await,
                "recent",
                "the camera whose event is on the second page"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The control of the test above: with the harness's frozen clock (no time passes between the pages) the second page is read.
/// It passes, which shows the failure above is the moving clock and not the world.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn with_a_frozen_clock_the_second_page_of_the_listing_is_read() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(two_page_world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            let queries = f.world().event_queries();
            assert!(queries.len() >= 2, "{queries:?}");
            assert_eq!(queries[1].from, queries[0].from);
            assert_eq!(attr(&page, "cam-main", "motion").await, "recent");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// `data-recap` is "the amber tile's recap loop" (`tiles::hooks::TILE_CLASS`). A camera whose recap was given up on and that then
/// has motion again is red (`active`): it has no recap loop, so its tile says `none`, not `gave-up`. `live.rs` `recap_given_up`
/// asks `recap_event`, which still names the closed, given-up event while the camera is active.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_active_tile_does_not_say_its_old_recap_was_given_up() {
    tokio::time::timeout(GUARD, async {
        // No recording: the recap is refused for good (`gave-up`), as in `motion_326`'s refused-recap test.
        let world = World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-main", "Garage")
            .unwrap()
            .with_event(&seed(
                1,
                "cam-main",
                T0 - 9 * MIN - 54_000,
                Some(T0 - 9 * MIN - 30_000),
            ))
            .unwrap();
        let (f, _hub) = start(world).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            f.wait_for(&format!("{} === 'gave-up'", tile_attr("cam-main", "recap")))
                .await
                .unwrap();
            f.world()
                .open_event(&seed(2, "cam-main", T0 - 1_000, None))
                .unwrap();
            f.wait_for(&format!("{} === 'active'", tile_attr("cam-main", "motion")))
                .await
                .unwrap();
            assert_eq!(
                attr(&page, "cam-main", "recap").await,
                "none",
                "a red tile has no recap loop"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
