//! Motion tiles on the live grid (task #326), through the real Leptos bundle in a real Chrome, the real `wardenlens-api` events
//! list, event socket, recap and clip routes over the fake world's events and recordings (`World::with_event`, `open_event`,
//! `close_event`) and the fake live hub. Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a condition on the
//! page, and the page's clock is the world's, moved only by `Fixture::advance`.
//!
//! The world: `cam-sub` "Front door", `cam-main` "Garage" and `cam-yard` "Back yard" (in that registry order). `cam-main` and
//! `cam-yard` have a minute of recording starting 10 minutes before the start of the world (`T0`), the recap's source. Times are
//! relative to `T0` (2026-01-15T12:00:00Z), the world's start and the page's clock.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, Run, START_UNIX_MS, Session, Theme, World, dist, password,
};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('live-page')";
const MIN: i64 = 60_000;
const T0: i64 = START_UNIX_MS;
/// The recent-motion window of the default preferences.
const WINDOW: i64 = 10 * MIN;
/// The event of the tests: inside the recording that starts 10 minutes before `T0`, closed 30 s before the window ends.
const STARTED: i64 = T0 - 9 * MIN - 54_000;
const ENDED: i64 = T0 - 9 * MIN - 30_000;
/// The instant the window ends: one window after the event's end, 30 s after the start of the world.
const BOUNDARY: i64 = ENDED + WINDOW;
/// One millisecond inside the window, and how far the clock moves to get there from the start of the world.
const JUST_INSIDE: i64 = BOUNDARY - 1;
const TO_JUST_INSIDE_MS: u64 = 29_999;
const _: () = assert!(JUST_INSIDE - T0 == 29_999);

fn seed(id: u64, camera: &'static str, start: i64, end: Option<i64>) -> EventSeed<'static> {
    EventSeed {
        id,
        camera,
        kind: "motion",
        started_at_ms: start,
        ended_at_ms: end,
    }
}

fn base_world() -> World {
    let run = Run {
        ago_ms: 10 * MIN,
        segments: 30,
    };
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        .with_camera("cam-yard", "Back yard")
        .unwrap()
        .with_recordings("cam-main", &[run])
        .unwrap()
        .with_recordings("cam-yard", &[run])
        .unwrap()
        .with_events()
}

async fn start(world: World) -> (Fixture, LiveHub) {
    let hub = LiveHub::new().unwrap();
    let ui = dist::load_default().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    let f = Fixture::start_live(world, ui, live).await.unwrap();
    (f, hub)
}

/// Signs in through the real login route (the browser keeps the cookie).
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

/// Opens the grid at 1280 px and waits until it has drawn the motion it was given and the event socket has delivered its snapshot.
async fn open_live(f: &Fixture) {
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'"))
        .await
        .unwrap();
}

fn tile(camera: &str) -> String {
    format!("document.querySelector('.live-tile[data-camera-id=\"{camera}\"]')")
}

/// A tile's `data-` attribute (camel-cased as `dataset` spells it).
fn tile_attr(camera: &str, name: &str) -> String {
    format!("{}?.dataset.{name}", tile(camera))
}

async fn attr(page: &Session, camera: &str, name: &str) -> String {
    page.evaluate(&format!("String({})", tile_attr(camera, name)))
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// The camera ids of the tiles in the order they are drawn: top to bottom, then left to right.
async fn visual_order(page: &Session) -> Vec<String> {
    page.evaluate(
        "[...document.querySelectorAll('.live-tile')].map((t) => { const r = t.getBoundingClientRect(); return [Math.round(r.top), Math.round(r.left), t.dataset.cameraId]; }).sort((a, b) => a[0] - b[0] || a[1] - b[1]).map((x) => x[2])",
    )
    .await
    .unwrap()
    .as_array()
    .unwrap()
    .iter()
    .map(|v| v.as_str().unwrap().to_owned())
    .collect()
}

fn recap_requests(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.starts_with("/api/v1/cameras/cam-main/recap"))
        .count()
}

/// Counts the object URLs of Blobs the page creates and revokes, from now on (the live tiles' media sources make object URLs too; they
/// are not Blobs).
const COUNT_URLS: &str = "(() => { const mine = new Set(); window.__urls = { made: 0, revoked: 0 }; const make = URL.createObjectURL.bind(URL); const revoke = URL.revokeObjectURL.bind(URL); URL.createObjectURL = (o) => { const u = make(o); if (o instanceof Blob) { mine.add(u); window.__urls.made += 1; } return u; }; URL.revokeObjectURL = (u) => { if (mine.delete(u)) window.__urls.revoked += 1; return revoke(u); }; return true; })()";

/// The first half of criterion 2: an `opened` message turns the tile red and moves it first, in the grid and not in the document.
async fn an_opened_event_turns_the_tile_red_and_first(f: &Fixture) {
    let page = f.page();
    f.world()
        .open_event(&seed(1, "cam-main", STARTED, None))
        .unwrap();
    f.wait_for(&format!("{} === 'active'", tile_attr("cam-main", "motion")))
        .await
        .unwrap();
    f.wait_for(&format!("{} === '0'", tile_attr("cam-main", "position")))
        .await
        .unwrap();
    assert_eq!(attr(&page, "cam-sub", "position").await, "1");
    assert_eq!(attr(&page, "cam-yard", "position").await, "2");
    assert_eq!(
        visual_order(&page).await,
        ["cam-main", "cam-sub", "cam-yard"]
    );
    // The outline is the red one: solid, inside the tile; the others have none.
    assert_eq!(
        page.evaluate(&format!("(() => {{ const s = getComputedStyle({}); return [s.outlineStyle, s.outlineWidth]; }})()", tile("cam-main"))).await.unwrap(),
        json!(["solid", "4px"])
    );
    assert_eq!(
        page.evaluate(&format!(
            "getComputedStyle({}).outlineStyle",
            tile("cam-sub")
        ))
        .await
        .unwrap(),
        "none"
    );
    assert_eq!(
        page.evaluate(
            "[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)"
        )
        .await
        .unwrap(),
        json!(["cam-sub", "cam-main", "cam-yard"]),
        "the DOM keeps the registry's order, so a moving tile never moves its video"
    );
    assert_eq!(recap_requests(f), 0, "an open event has no recap");
}

/// The second half of criterion 2: `closed` turns the tile amber and the recap is fetched once and loops at twice real time over the
/// live picture, whose request is gone while it plays.
async fn a_closed_event_turns_the_tile_amber_and_loops_the_recap(f: &Fixture) {
    let page = f.page();
    f.world().close_event(1, ENDED).unwrap();
    f.wait_for(&format!("{} === 'recent'", tile_attr("cam-main", "motion")))
        .await
        .unwrap();
    f.wait_for(&format!("{} === 'playing'", tile_attr("cam-main", "recap")))
        .await
        .unwrap();
    assert_eq!(recap_requests(f), 1);
    let recap = format!("{}.querySelector('.tile-recap')", tile("cam-main"));
    assert_eq!(
        page.evaluate(&format!("(() => {{ const v = {recap}; return [v.hidden, v.loop, v.muted, v.playbackRate, v.defaultPlaybackRate, v.paused, v.src.startsWith('blob:')]; }})()")).await.unwrap(),
        json!([false, true, true, 2, 2, false, true])
    );
    assert_eq!(attr(&page, "cam-main", "recapSpeed").await, "2");
    assert_eq!(
        page.evaluate(&format!(
            "getComputedStyle({}).outlineStyle",
            tile("cam-main")
        ))
        .await
        .unwrap(),
        "dashed"
    );
    f.wait_for(&format!(
        "{} === 'stopped'",
        tile_attr("cam-main", "streamState")
    ))
    .await
    .unwrap();
    // It stays first (recent beats idle).
    assert_eq!(
        visual_order(&page).await,
        ["cam-main", "cam-sub", "cam-yard"]
    );
    // The recap really decodes: it plays on, not just reports playing.
    f.wait_for(&format!(
        "(() => {{ const v = {recap}; return v.readyState >= 2 && v.currentTime > 0; }})()"
    ))
    .await
    .unwrap();
}

/// Criterion 3: the window passes on the injected clock. It ends exactly one window after the event's end (`ENDED + WINDOW`): one
/// millisecond before, the tile is still amber; at the boundary it is idle, the recap has given its object URL back and the live
/// picture returns.
async fn the_window_passes_and_the_tile_is_idle_again(f: &Fixture) {
    let page = f.page();
    f.advance(Duration::from_millis(TO_JUST_INSIDE_MS))
        .await
        .unwrap();
    f.wait_for(&format!(
        "Number({PAGE}.dataset.motionNow) >= {JUST_INSIDE}"
    ))
    .await
    .unwrap();
    assert_eq!(
        attr(&page, "cam-main", "motion").await,
        "recent",
        "one millisecond inside the window"
    );
    f.advance(Duration::from_millis(1)).await.unwrap();
    f.wait_for(&format!("{} === 'idle'", tile_attr("cam-main", "motion")))
        .await
        .unwrap();
    f.wait_for(&format!("{} === 'none'", tile_attr("cam-main", "recap")))
        .await
        .unwrap();
    let recap = format!("{}.querySelector('.tile-recap')", tile("cam-main"));
    assert_eq!(
        page.evaluate(&format!(
            "(() => {{ const v = {recap}; return [v.hidden, v.hasAttribute('src')]; }})()"
        ))
        .await
        .unwrap(),
        json!([true, false])
    );
    assert_eq!(
        page.evaluate("window.__urls").await.unwrap(),
        json!({ "made": 1, "revoked": 1 }),
        "every object URL the recap made was revoked"
    );
    f.wait_for(&format!(
        "{} === 'playing'",
        tile_attr("cam-main", "streamState")
    ))
    .await
    .unwrap();
    assert_eq!(
        visual_order(&page).await,
        ["cam-sub", "cam-main", "cam-yard"]
    );
    assert_eq!(recap_requests(f), 1, "one recap for one event");
}

/// Criteria 2 and 3 in one life of a tile: idle, opened (red, first), closed (amber, recap at 2x), idle again after the window.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_tile_goes_idle_red_amber_and_idle_again() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(base_world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            page.evaluate(COUNT_URLS).await.unwrap();
            // Idle, in the registry's order, nothing asked of the recap route.
            for camera in ["cam-sub", "cam-main", "cam-yard"] {
                assert_eq!(attr(&page, camera, "motion").await, "idle", "{camera}");
                assert_eq!(attr(&page, camera, "recap").await, "none", "{camera}");
            }
            assert_eq!(
                visual_order(&page).await,
                ["cam-sub", "cam-main", "cam-yard"]
            );
            assert_eq!(recap_requests(f), 0);
            an_opened_event_turns_the_tile_red_and_first(f).await;
            a_closed_event_turns_the_tile_amber_and_loops_the_recap(f).await;
            the_window_passes_and_the_tile_is_idle_again(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// History: an event that closed before the page loaded makes its tile amber and first from the listing alone, and the recap
/// loops; an event the listing calls open that the socket does not know (it closed between the two reads) never holds a tile red.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn events_from_before_the_page_loaded_color_the_tiles() {
    tokio::time::timeout(GUARD, async {
        let world = base_world()
            .with_event(&seed(1, "cam-yard", STARTED, Some(ENDED)))
            .unwrap()
            .with_event(&seed(2, "cam-sub", T0 - MIN, None))
            .unwrap();
        let (f, _hub) = start(world).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            assert_eq!(attr(&page, "cam-sub", "motion").await, "active");
            assert_eq!(attr(&page, "cam-yard", "motion").await, "recent");
            assert_eq!(attr(&page, "cam-main", "motion").await, "idle");
            assert_eq!(
                visual_order(&page).await,
                ["cam-sub", "cam-yard", "cam-main"]
            );
            f.wait_for(&format!("{} === 'playing'", tile_attr("cam-yard", "recap")))
                .await
                .unwrap();
            // The listing is read at the load, after the first snapshot, and once more some seconds later (#829). Each is one bounded
            // page, from two hours back, with no kind.
            f.wait_for("performance.getEntriesByType('resource').filter((e) => e.name.includes('/api/v1/events?')).length === 3")
                .await
                .unwrap();
            let queries = f.world().event_queries();
            assert_eq!(queries.len(), 3, "{queries:?}");
            for query in &queries {
                assert_eq!(query.from.as_deref(), Some("2026-01-15T10:00:00.000Z"));
                assert_eq!(query.limit.as_deref(), Some("100"));
                assert_eq!(
                    (&query.kind, &query.to, &query.cursor, &query.show),
                    (&None, &None, &None, &None)
                );
            }
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 4: opening a camera with no active motion and a recent event starts playback at the event's start and marks the events
/// on the timeline; a camera with active motion opens live (its open event is marked too), and an idle one opens live.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_camera_with_a_recent_event_opens_at_the_event_and_marks_it_on_the_timeline() {
    tokio::time::timeout(GUARD, async {
        let world = base_world()
            .with_event(&seed(1, "cam-main", STARTED, Some(ENDED)))
            .unwrap()
            .with_event(&seed(2, "cam-sub", T0 - MIN, None))
            .unwrap();
        let (f, _hub) = start(world).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            // Click the recent tile, like a user.
            page.evaluate(&format!("{}.querySelector('.tile-open').click()", tile("cam-main"))).await.unwrap();
            f.wait_for("document.getElementById('live-full')?.dataset.view === 'recorded'")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("location.pathname + location.search").await.unwrap(),
                format!("/live/cam-main?t={STARTED}")
            );
            f.wait_for(&format!(
                "document.getElementById('live-playback')?.dataset.clipState === 'none' && document.getElementById('live-playback')?.dataset.playhead === '{STARTED}'"
            ))
            .await
            .unwrap();
            f.wait_for("document.getElementById('live-timeline')?.dataset.recordings === 'ready'").await.unwrap();
            assert_eq!(
                page.evaluate("[document.getElementById('live-timeline').dataset.events, document.querySelectorAll('#live-timeline .timeline-event').length]").await.unwrap(),
                json!(["1", 1])
            );
            // The clip was asked for at the event's start.
            let clips = f.world().clip_requests();
            assert_eq!(clips.len(), 1, "{clips:?}");
            assert!(clips[0].from_ms <= STARTED && STARTED < clips[0].to_ms, "{clips:?}");
            // Going back to the grid and live (the Go live button) is the user's choice and sticks: it is not sent to the event again.
            page.evaluate("document.getElementById('live-go-live').click()").await.unwrap();
            f.wait_for("document.getElementById('live-full')?.dataset.view === 'live'").await.unwrap();
            assert_eq!(page.evaluate("location.search").await.unwrap(), "");
            // A deep link to a camera with an open event opens live, with its event marked.
            f.open("/live/cam-sub").await.unwrap();
            f.wait_for(&format!("{READY} === 'live' && document.getElementById('live-full')?.dataset.view === 'live'")).await.unwrap();
            f.wait_for("document.getElementById('live-timeline')?.dataset.recordings === 'ready'").await.unwrap();
            assert_eq!(page.evaluate("location.search").await.unwrap(), "");
            assert_eq!(page.evaluate("document.querySelectorAll('#live-timeline .timeline-event').length").await.unwrap(), 1);
            // A camera with no event opens live and has no marker.
            f.open("/live/cam-yard").await.unwrap();
            f.wait_for(&format!("{READY} === 'live' && document.getElementById('live-full')?.dataset.view === 'live'")).await.unwrap();
            f.wait_for("document.getElementById('live-timeline')?.dataset.recordings === 'ready'").await.unwrap();
            assert_eq!(page.evaluate("document.querySelectorAll('#live-timeline .timeline-event').length").await.unwrap(), 0);
            assert_eq!(page.evaluate("location.search").await.unwrap(), "");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Wraps `fetch` so that the page's recap requests are counted: how many are open at once (from the request to the end of the body)
/// and how many were made.
const COUNT_RECAPS: &str = "(() => { window.__recap = { open: 0, max: 0, total: 0 }; const f = window.fetch.bind(window); window.fetch = (...a) => { if (!String(a[0]).includes('/recap')) return f(...a); const r = window.__recap; r.open += 1; r.total += 1; r.max = Math.max(r.max, r.open); let done = false; const end = () => { if (!done) { done = true; r.open -= 1; } }; return f(...a).then((res) => { const blob = res.blob.bind(res); res.blob = () => blob().finally(end); if (!res.ok) end(); return res; }, (e) => { end(); throw e; }); }; return true; })()";

/// Five cameras with a recording each (`cam-1` to `cam-5`), for the tests that open and close many events.
fn five_cameras_world() -> World {
    let run = Run {
        ago_ms: 10 * MIN,
        segments: 30,
    };
    let mut world = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    for (id, name) in [
        ("cam-1", "One"),
        ("cam-2", "Two"),
        ("cam-3", "Three"),
        ("cam-4", "Four"),
        ("cam-5", "Five"),
    ] {
        world = world
            .with_camera(id, name)
            .unwrap()
            .with_recordings(id, &[run])
            .unwrap();
    }
    world.with_events()
}

const CAMERAS: [&str; 5] = ["cam-1", "cam-2", "cam-3", "cam-4", "cam-5"];

/// Opens one event per camera of the first `count` and closes them all, the last camera last: that many cameras with recent motion at
/// once.
async fn events_open_and_close(f: &Fixture, count: usize) {
    for (id, camera) in (1_u64..).zip(CAMERAS.iter().take(count)) {
        f.world()
            .open_event(&seed(id, camera, STARTED, None))
            .unwrap();
    }
    f.wait_for(&format!(
        "document.querySelectorAll('.live-tile[data-motion=\"active\"]').length === {count}"
    ))
    .await
    .unwrap();
    for id in (1_u64..).take(count) {
        // The ends are a second apart, the first camera's first.
        let at = ENDED.saturating_add(i64::try_from(id).unwrap().saturating_mul(1_000));
        f.world().close_event(id, at).unwrap();
    }
}

/// The fetch gate: four cameras with recent motion at once fetch their recaps one after the other, never two in flight (the server
/// keeps two media slots free for clips and downloads), and all four play, each holding one object URL.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn four_recaps_are_fetched_one_at_a_time() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(five_cameras_world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            page.evaluate(COUNT_URLS).await.unwrap();
            page.evaluate(COUNT_RECAPS).await.unwrap();
            events_open_and_close(f, 4).await;
            f.wait_for(
                "document.querySelectorAll('.live-tile[data-recap=\"playing\"]').length === 4",
            )
            .await
            .unwrap();
            let recap = page.evaluate("window.__recap").await.unwrap();
            assert_eq!(
                recap,
                json!({ "open": 0, "max": 1, "total": 4 }),
                "one at a time, one request each"
            );
            assert_eq!(
                page.evaluate("window.__urls").await.unwrap(),
                json!({ "made": 4, "revoked": 0 })
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The memory bound: of five cameras with recent motion at once only the four with the latest ends hold a recap (a recap is a clip in
/// memory), and every object URL made for a recap that was dropped on the way was revoked: what is held is what plays. A recap that
/// is dropped while it is being read leaves its aborted request to wind down while the next starts, so two may overlap at most.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn at_most_four_tiles_hold_a_recap() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(five_cameras_world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            page.evaluate(COUNT_URLS).await.unwrap();
            page.evaluate(COUNT_RECAPS).await.unwrap();
            events_open_and_close(f, 5).await;
            f.wait_for(
                "document.querySelectorAll('.live-tile[data-recap=\"playing\"]').length === 4",
            )
            .await
            .unwrap();
            f.wait_for(
                "document.querySelectorAll('.live-tile[data-motion=\"recent\"]').length === 5",
            )
            .await
            .unwrap();
            // The camera whose event ended first is the one without a recap; the other four loop.
            assert_eq!(attr(&page, "cam-1", "recap").await, "none");
            for camera in ["cam-2", "cam-3", "cam-4", "cam-5"] {
                assert_eq!(attr(&page, camera, "recap").await, "playing", "{camera}");
            }
            let recap = page.evaluate("window.__recap").await.unwrap();
            assert!(recap["max"].as_u64().unwrap() <= 2, "{recap}");
            assert_eq!(recap["open"], 0, "{recap}");
            assert!(recap["total"].as_u64().unwrap() >= 4, "{recap}");
            let urls = page.evaluate("window.__urls").await.unwrap();
            assert_eq!(
                urls["made"].as_u64().unwrap() - urls["revoked"].as_u64().unwrap(),
                4,
                "four held, the rest given back: {urls}"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A recap the server refuses (no recording covers the event: `404`) leaves the tile amber with its live picture and says so
/// (`data-recap="gave-up"`): a `404` is final for the event (ADR 0008 section 10; only `425` is "not indexed yet"), so the page
/// gives up on it. The attribute is the page's decision made visible (`motion::recap_attribute`), and the one request is the
/// consequence, not the proof: this test fails if the page asks again for a refusal that cannot change (the other half is
/// `a_recap_that_may_come_good_is_asked_again_not_given_up`). The wait before any ask again is 30 s of the page's own timer, so
/// the count of requests alone could not tell "gave up" from "is waiting" inside this test's budget.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_refused_recap_keeps_the_live_picture_on_an_amber_tile() {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-main", "Garage")
            .unwrap()
            .with_event(&seed(1, "cam-main", STARTED, Some(ENDED)))
            .unwrap();
        let (f, hub) = start(world).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            f.wait_for(&format!("{} === 'gave-up'", tile_attr("cam-main", "recap")))
                .await
                .unwrap();
            assert_eq!(attr(&page, "cam-main", "motion").await, "recent");
            assert_eq!(
                page.evaluate(&format!(
                    "{}.querySelector('.tile-recap').hidden",
                    tile("cam-main")
                ))
                .await
                .unwrap(),
                true
            );
            // The live picture is still there: the tile streams.
            f.wait_for(&format!(
                "{} === 'playing'",
                tile_attr("cam-main", "streamState")
            ))
            .await
            .unwrap();
            hub.wait_until("the tile streams", Duration::from_secs(20), |s| s.open == 1)
                .await
                .unwrap();
            assert_eq!(recap_requests(f), 1);
            // Still given up once the page has settled: the attribute is the decision, not a phase of a retry.
            assert_eq!(attr(&page, "cam-main", "recap").await, "gave-up");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Answers every recap request with a `425` (not indexed yet) from inside the page, and counts them in `window.__r425`.
const ANSWER_425: &str = "(() => { window.__r425 = 0; const f = window.fetch.bind(window); window.fetch = (...a) => { if (!String(a[0]).includes('/recap')) return f(...a); window.__r425 += 1; return Promise.resolve(new Response('{\"error\":\"too_early\"}', { status: 425, headers: { 'content-type': 'application/json' } })); }; return true; })()";

/// A recap the server answers `425` (the event's recording is not indexed yet) is asked for again: the tile says `failed` (it
/// will ask again after 30 s), keeps the live picture and has not given up. The mirror of the test above: a page that ignored
/// `recap_is_asked_again` and gave up on every refusal would say `gave-up` here and never get to `failed`.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_recap_that_may_come_good_is_asked_again_not_given_up() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(five_cameras_world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            page.evaluate(ANSWER_425).await.unwrap();
            events_open_and_close(f, 1).await;
            f.wait_for(&format!("{} === 'failed'", tile_attr("cam-1", "recap")))
                .await
                .unwrap();
            assert_eq!(attr(&page, "cam-1", "motion").await, "recent");
            assert_eq!(page.evaluate("window.__r425").await.unwrap(), json!(1));
            assert_eq!(
                page.evaluate(&format!(
                    "{}.querySelector('.tile-recap').hidden",
                    tile("cam-1")
                ))
                .await
                .unwrap(),
                true
            );
            // It is waiting, not finished: the status is `failed`, never `gave-up`, and nothing else asked.
            assert_eq!(attr(&page, "cam-1", "recap").await, "failed");
            assert_eq!(page.evaluate("window.__r425").await.unwrap(), json!(1));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Leaving the page (to Recent, in the page's own navigation) ends every recap: each object URL is revoked and the fetch gate is
/// given back, so the next visit starts from nothing.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn leaving_the_page_gives_every_recap_back() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(five_cameras_world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            page.evaluate(COUNT_URLS).await.unwrap();
            events_open_and_close(f, 5).await;
            f.wait_for(
                "document.querySelectorAll('.live-tile[data-recap=\"playing\"]').length === 4",
            )
            .await
            .unwrap();
            page.evaluate("document.querySelector('a[href=\"/recent\"]').click()")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            f.wait_for("window.__urls.made > 0 && window.__urls.made === window.__urls.revoked")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("document.querySelectorAll('.live-tile').length")
                    .await
                    .unwrap(),
                0
            );
            // Back on the grid, a recap is wanted again and starts (the gate was given back).
            page.evaluate("document.querySelector('a[href=\"/live\"]').click()")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            f.wait_for(
                "document.querySelectorAll('.live-tile[data-recap=\"playing\"]').length === 4",
            )
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A world of the one camera `cam-main` "Garage", with a minute of recording and `event` (if any) in its history.
fn one_camera_world(event: Option<EventSeed<'static>>) -> World {
    let world = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-main", "Garage")
        .unwrap()
        .with_recordings(
            "cam-main",
            &[Run {
                ago_ms: 10 * MIN,
                segments: 30,
            }],
        )
        .unwrap()
        .with_events();
    match event {
        Some(e) => world.with_event(&e).unwrap(),
        None => world,
    }
}

/// One baseline matrix of the grid: the camera in `state` (`data-motion`) drawn with `outline` (its computed `outline-style`), at 360,
/// 768, 1280, 1920 and 2560 px, light and dark, each compared with its committed baseline (`live-motion-<state>.<width>.<theme>`,
/// ADR 0011 sections 6 and 7). The page is hidden first, which closes the live request and pauses the recap. The tile's picture
/// box (`data-wl-live`, #637) is masked by the inspector sheet, so the shot holds the box's black and the tile's outline and
/// text, not a frame of the live video or of the recap (a moving loop inside the masked box: its state is asserted from the DOM,
/// `data-recap`, below). `WARDENLENS_BLESS=1` writes a baseline whose comparison failed (refused in CI).
async fn state_shots(
    state: &'static str,
    outline: &'static str,
    event: Option<EventSeed<'static>>,
) {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(one_camera_world(event)).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            assert_eq!(attr(&page, "cam-main", "motion").await, state);
            if state == "recent" {
                f.wait_for(&format!("{} === 'playing'", tile_attr("cam-main", "recap")))
                    .await
                    .unwrap();
            }
            page.evaluate("(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()")
                .await
                .unwrap();
            hub.wait_until("no stream while shooting", Duration::from_secs(20), |s| s.open == 0)
                .await
                .unwrap();
            if state == "recent" {
                f.wait_for(&format!("{} === 'paused'", tile_attr("cam-main", "recap")))
                    .await
                    .unwrap();
            }
            let baselines = f.baselines().unwrap();
            let page_name = format!("live-motion-{state}");
            f.matrix(&page_name, &baselines, async |f, width, _theme| {
                // Read from the DOM so a baseline blessed with the wrong state cannot pass quietly: the one tile is in the state, drawn
                // with its outline, and inside the window.
                let seen = f
                    .page()
                    .evaluate(&format!(
                        "(() => {{ const w = innerWidth; const tiles = [...document.querySelectorAll('.live-tile')]; return {{ width: w === {width}, overflow: document.documentElement.scrollWidth <= w, inside: tiles.every((t) => {{ const r = t.getBoundingClientRect(); return r.left >= -0.5 && r.right <= w + 0.5; }}), tiles: tiles.map((t) => [t.dataset.cameraId, t.dataset.motion, getComputedStyle(t).outlineStyle]) }}; }})()"
                    ))
                    .await?;
                assert_eq!(
                    seen,
                    json!({ "width": true, "overflow": true, "inside": true, "tiles": [["cam-main", state, outline]] }),
                    "the {state} tile at {width} px"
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

/// Criterion 5, active: a red, solid outline.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_active_tile_shots_at_every_width_and_theme() {
    state_shots("active", "solid", Some(seed(1, "cam-main", T0 - MIN, None))).await;
}

/// Criterion 5, recent: an amber, dashed outline over the (masked) recap box.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_recent_tile_shots_at_every_width_and_theme() {
    state_shots(
        "recent",
        "dashed",
        Some(seed(1, "cam-main", STARTED, Some(ENDED))),
    )
    .await;
}

/// Criterion 5, idle: no outline.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_idle_tile_shots_at_every_width_and_theme() {
    state_shots("idle", "none", None).await;
}
