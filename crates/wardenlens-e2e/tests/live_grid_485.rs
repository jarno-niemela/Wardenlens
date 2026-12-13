//! The adaptive live grid in a real browser (task #485, split out of #303), through the real Leptos bundle in a real Chrome and the
//! real `wardenlens-api` camera routes over the fake world. Loopback only, an ephemeral port (never 8080), no sleeps: every wait is
//! a condition on the page, and the page's clock is the world's (2026-01-15T12:00:00Z), moved only by `Fixture::advance`.
//!
//! The world has no live video (no live settings: a tile has no stream to play), so every tile is a still box and a shot is
//! byte-stable without the `[data-wl-live]` mask doing any work. Cameras are synthetic: `cam-a`, `cam-b`, ... (ARCH-7).
//!
//! What it measures: resizing the window re-lays the grid without a reload; the grid at widths 360, 768, 1280, 1920 and 2560, light and
//! dark, with 0, 1, 5 and 12 cameras (committed baselines `live-grid-<n>.<width>.<theme>`, ADR 0011 sections 6 and 7); an offline
//! camera's tile shows the reason and the time the fake API gave it, worded as the UI words them.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::{Value, json};
use wardenlens_core::camera::{LastFailure, LinkState, LinkStatus};
use wardenlens_core::connection::FailureKind;
use wardenlens_core::time::Timestamp;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, START_UNIX_MS, Session, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

/// The id of the `i`-th synthetic camera: `cam-a`, `cam-b`, ... (at most 26).
fn id(i: usize) -> String {
    let letter = char::from(b'a'.saturating_add(u8::try_from(i).unwrap()));
    format!("cam-{letter}")
}

/// A world with `n` synthetic cameras (named as their ids) and the events routes on, so the page's motion feed settles.
fn world(n: usize) -> World {
    let mut w = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_events();
    for i in 0..n {
        w = w.with_camera(&id(i), &id(i)).unwrap();
    }
    w
}

fn at(ms_before: i64) -> Timestamp {
    Timestamp::from_unix_millis(START_UNIX_MS.saturating_sub(ms_before))
}

fn link(
    state: LinkState,
    since_ago: i64,
    failure: Option<(FailureKind, i64)>,
    attempts: u32,
) -> LinkStatus {
    LinkStatus {
        state,
        since: at(since_ago),
        last_failure: failure.map(|(kind, ago)| LastFailure { kind, at: at(ago) }),
        attempts,
    }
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

/// Opens `/live` after signing in and waits until the grid shows the `n`
/// cameras' tiles (the ones it fits) and the event socket has delivered its snapshot.
async fn open_live(f: &Fixture, n: usize) {
    sign_in(f).await;
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    f.wait_for(&format!(
        "(() => {{ const g = document.getElementById('live-grid'); return !!g && g.dataset.total === '{n}' && document.querySelectorAll('.live-tile').length === Number(g.dataset.visible) && document.getElementById('live-page').dataset.motionFeed === 'synced'; }})()"
    ))
    .await
    .unwrap();
}

/// The page's own view of the grid: the columns it reports, the columns the tile boxes draw (distinct left edges), how many tiles it says
/// it shows, and the boxes of the tiles (rounded to whole pixels).
const GRID: &str = "(() => { const g = document.getElementById('live-grid'); const r = (e) => { const b = e.getBoundingClientRect(); return [b.x, b.y, b.width, b.height].map(Math.round); }; const tiles = [...document.querySelectorAll('.live-tile')]; return { width: innerWidth, drawn: new Set(tiles.map((t) => r(t)[0])).size, columns: Number(g.dataset.columns), visible: Number(g.dataset.visible), total: Number(g.dataset.total), tiles: tiles.map((t) => [t.dataset.cameraId, ...r(t)]) }; })()";

async fn grid(page: &Session) -> Value {
    page.evaluate(GRID).await.unwrap()
}

/// Resizing the window re-lays the grid without a reload: the page keeps a marker that only the same document holds, the
/// navigation count stays 1, and the columns (as the grid reports them and as the tile boxes draw them) and the box of each tile
/// change with the width, in both directions. The rows are the number of columns that fit, so the same five cameras are in one row
/// at 2560 px and in several at 360 px.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn resizing_the_window_re_lays_the_grid_without_a_reload() {
    tokio::time::timeout(GUARD, async {
        let f = Fixture::start(world(5), dist::load_default().unwrap()).await.unwrap();
        f.run(async |f| {
            open_live(f, 5).await;
            let page = f.page();
            page.evaluate("(() => { window.__same_document = 'yes'; return true; })()").await.unwrap();
            let mut seen = Vec::new();
            // Wide, narrow, wide again: the layout follows the width each time.
            for width in [2560, 360, 1280, 360, 2560] {
                f.set_view(width, Theme::Light).await.unwrap();
                page.wait_for(&format!(
                    "(() => {{ const g = document.getElementById('live-grid'); return innerWidth === {width} && g.dataset.tileWidth === String(Math.round(document.querySelector('.live-tile').getBoundingClientRect().width)); }})()"
                ))
                .await
                .unwrap();
                let g = grid(&page).await;
                assert_eq!(g["width"], width, "the viewport");
                assert_eq!(g["total"], 5);
                // The grid shows as many tiles as fit at the width (down to one at 360 px) and counts the rest in "+N more".
                let visible = g["visible"].as_u64().unwrap();
                assert!((1..=5).contains(&visible), "{g}");
                assert_eq!(u64::try_from(g["tiles"].as_array().unwrap().len()).unwrap(), visible, "the tiles drawn are the tiles shown at {width} px: {g}");
                let more = page.evaluate("document.getElementById('live-more').dataset.moreCount").await.unwrap();
                assert_eq!(more, json!((5 - visible).to_string()), "the +N more strip at {width} px");
                let columns = g["columns"].as_u64().unwrap();
                assert!(columns >= 1, "{g}");
                assert_eq!(
                    g["drawn"].as_u64().unwrap(),
                    columns.min(visible),
                    "the tiles are drawn in the columns the grid reports at {width} px: {g}"
                );
                seen.push((width, columns, g));
                // No reload: the same document (a marker on `window`), one navigation entry, and the ready marker is back.
                let same = page
                    .evaluate("[window.__same_document, performance.getEntriesByType('navigation').length, document.documentElement.getAttribute('data-wl-ready')]")
                    .await
                    .unwrap();
                assert_eq!(same, json!(["yes", 1, "live"]), "the page reloaded on a resize to {width} px");
            }
            let columns_at = |w: u32| seen.iter().find(|(x, _, _)| *x == w).map(|(_, c, _)| *c).unwrap();
            assert!(columns_at(360) < columns_at(2560), "{} columns at 360 px, {} at 2560 px", columns_at(360), columns_at(2560));
            // The same width gives the same layout whichever way it was reached.
            let at_360: Vec<&Value> = seen.iter().filter(|(w, _, _)| *w == 360).map(|(_, _, g)| g).collect();
            assert_eq!(at_360[0], at_360[1], "360 px is laid out the same after a round trip");
            let at_2560: Vec<&Value> = seen.iter().filter(|(w, _, _)| *w == 2560).map(|(_, _, g)| g).collect();
            assert_eq!(at_2560[0], at_2560[1], "2560 px is laid out the same after a round trip");
            let tile_a = |g: &Value| g["tiles"][0][3].as_i64().unwrap();
            assert!(tile_a(at_360[0]) != tile_a(at_2560[0]), "the tile boxes did not change with the width");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The offline tile table: camera, its connection status in the fake API, the reason text and the time text the tile shows, and
/// the `data-offline-reason`. The page's clock is the world's start, so "ago" is exact.
fn offline_table() -> Vec<(String, LinkStatus, &'static str, &'static str, &'static str)> {
    vec![
        (
            id(0),
            link(LinkState::Degraded(FailureKind::Timeout), 3 * HOUR, None, 5),
            "Timed out",
            "state changed 3 h ago",
            "timeout",
        ),
        (
            id(1),
            link(
                LinkState::Backoff,
                HOUR,
                Some((FailureKind::Refused, 5 * MIN)),
                2,
            ),
            "Connection refused",
            "last failed 5 min ago",
            "refused",
        ),
        (
            id(2),
            link(LinkState::Degraded(FailureKind::Auth), 2 * DAY, None, 9),
            "Authentication failed",
            "state changed 2 d ago",
            "auth",
        ),
        (
            id(3),
            link(
                LinkState::Backoff,
                10 * MIN,
                Some((FailureKind::Protocol, 30_000)),
                1,
            ),
            "Protocol error",
            "last failed under a minute ago",
            "protocol",
        ),
        (
            id(4),
            link(
                LinkState::Backoff,
                59 * MIN,
                Some((FailureKind::Other, 59 * MIN)),
                1,
            ),
            "Connection failed",
            "last failed 59 min ago",
            "other",
        ),
        (
            id(5),
            link(LinkState::Backoff, 5 * MIN, None, 1),
            "Not responding",
            "state changed 5 min ago",
            "unknown",
        ),
        (
            id(6),
            link(
                LinkState::Connecting,
                4 * HOUR,
                Some((FailureKind::Timeout, 4 * HOUR)),
                3,
            ),
            "Timed out",
            "last failed 4 h ago",
            "timeout",
        ),
    ]
}

/// An offline camera's tile shows the reason and the time the fake API gave it, worded as the UI words them (the failure's time
/// when there is one, else when the state began), and carries them as `data-offline-reason` and `data-offline-since`. Cameras that
/// stream, that are connecting for the first time or that are not supervised show no offline line.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_offline_camera_tile_shows_the_reason_and_the_time_from_the_api() {
    tokio::time::timeout(GUARD, async {
        let table = offline_table();
        let mut w = world(8);
        for (camera, status, ..) in &table {
            w = w.with_link(camera, *status).unwrap();
        }
        // Not offline: a camera that streams.
        w = w.with_link(&id(7), link(LinkState::Streaming, HOUR, None, 0)).unwrap();
        let f = Fixture::start(w, dist::load_default().unwrap()).await.unwrap();
        f.run(async |f| {
            // Eight cameras, the default maximum of tiles: seven offline ones and one that streams, all shown at 2560 px.
            sign_in(f).await;
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            f.set_view(2560, Theme::Light).await.unwrap();
            f.wait_for("document.querySelectorAll('.live-tile').length === 8").await.unwrap();
            let page = f.page();
            for (camera, status, reason, time, attr) in &table {
                let tile = format!(".live-tile[data-camera-id=\"{camera}\"]");
                page.wait_for(&format!("!!document.querySelector('{tile} [data-hook=\"tile-offline-since\"]')")).await.unwrap();
                let shown = page
                    .evaluate(&format!(
                        "(() => {{ const t = document.querySelector('{tile}'); const text = (h) => t.querySelector('[data-hook=\"' + h + '\"]')?.textContent; return {{ state: t.dataset.tileState, reason: text('tile-offline-reason'), time: text('tile-offline-since'), attr: t.dataset.offlineReason, since: t.dataset.offlineSince, line: t.querySelector('.tile-offline')?.textContent }}; }})()"
                    ))
                    .await
                    .unwrap();
                let reported = status.last_failure.map_or(status.since, |f| f.at).as_unix_millis();
                assert_eq!(
                    shown,
                    json!({ "state": "offline", "reason": reason, "time": time, "attr": attr, "since": reported.to_string(), "line": format!("{reason} \u{b7} {time}") }),
                    "the offline tile of {camera}"
                );
            }
            // The colour of the offline line, light and under the emulated dark scheme (the system setting, no `data-theme`): the dark
            // red `#ff8a80`, which reads on the dark surface, and not the light theme's `#b3261e` (2.5:1 on `#181c23`).
            let color = "(() => { const t = document.querySelector('.live-tile[data-camera-id=\"cam-a\"]'); return [getComputedStyle(t.querySelector('.tile-offline')).color, getComputedStyle(t).borderTopColor]; })()";
            assert_eq!(page.evaluate(color).await.unwrap(), json!(["rgb(179, 38, 30)", "rgb(179, 38, 30)"]), "light");
            f.set_view(2560, Theme::Dark).await.unwrap();
            assert_eq!(page.evaluate(color).await.unwrap(), json!(["rgb(255, 138, 128)", "rgb(255, 138, 128)"]), "dark");
            // Not offline: no line, no reason.
            for camera in [id(7)] {
                let shown = page
                    .evaluate(&format!(
                        "(() => {{ const t = document.querySelector('.live-tile[data-camera-id=\"{camera}\"]'); return [t.dataset.tileState, t.querySelector('.tile-offline') === null, t.dataset.offlineReason ?? null]; }})()"
                    ))
                    .await
                    .unwrap();
                assert_eq!(shown, json!(["idle", true, null]), "{camera} is not offline");
            }
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The cameras of each screenshot row. The rows with five and twelve cameras carry one offline camera (`cam-a`, the first tile, so it shows at every width), so its tile is in
/// the baselines at every width.
const COUNTS: [usize; 4] = [0, 1, 5, 12];

/// The grid at every width and theme with `n` cameras against the committed baselines `live-grid-<n>.<width>.<theme>`, and the
/// page's own checks at each: the viewport is the width, nothing scrolls sideways, every tile is inside the viewport, no two
/// tiles overlap, the grid draws the tiles it says (at most eight, the default maximum) and the notice is the empty one for no
/// cameras and none otherwise. `WARDENLENS_BLESS=1` writes a baseline whose comparison failed (refused in CI).
async fn grid_shots(n: usize) {
    tokio::time::timeout(GUARD, async {
        let mut w = world(n);
        if n >= 5 {
            w = w
                .with_link(&id(0), link(LinkState::Degraded(FailureKind::Timeout), 3 * HOUR, None, 5))
                .unwrap();
        }
        let f = Fixture::start(w, dist::load_default().unwrap()).await.unwrap();
        f.run(async |f| {
            if n == 0 {
                open_empty(f).await;
            } else {
                open_live(f, n).await;
            }
            let baselines = f.baselines().unwrap();
            // At most eight tiles (the default maximum), and at least one whenever there is a camera, at any width.
            let shown = n.min(8);
            let least = usize::from(n > 0);
            f.matrix(&format!("live-grid-{n}"), &baselines, async |f, width, _theme| {
                f.wait_for(&format!(
                    "innerWidth === {width} && document.querySelectorAll('.live-tile').length === Number(document.getElementById('live-grid').dataset.visible)"
                ))
                .await?;
                let state = f
                    .page()
                    .evaluate(&format!(
                        "(() => {{ const w = innerWidth; const tiles = [...document.querySelectorAll('.live-tile')].map((t) => t.getBoundingClientRect()); const overlap = tiles.some((a, i) => tiles.some((b, j) => i < j && a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5)); const g = document.getElementById('live-grid'); return {{ width: w, sideways: document.documentElement.scrollWidth > w, inside: tiles.every((r) => r.left >= -0.5 && r.right <= w + 0.5 && r.width > 0 && r.height > 0), overlap, fits: tiles.length === Number(g.dataset.visible) && tiles.length >= {least} && tiles.length <= {shown}, more: document.getElementById('live-more').dataset.moreCount === String({n} - tiles.length), total: Number(g.dataset.total), notice: document.getElementById('live-notice').dataset.notice, offline: document.querySelectorAll('.live-tile[data-tile-state=\"offline\"]').length }}; }})()"
                    ))
                    .await?;
                assert_eq!(
                    state,
                    json!({ "width": width, "sideways": false, "inside": true, "overlap": false, "fits": true, "more": true, "total": n, "notice": if n == 0 { "empty" } else { "none" }, "offline": usize::from(n >= 5) }),
                    "the grid of {n} cameras at {width} px"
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

/// The login, then `/live` with no cameras at 1280 px: the empty notice and no tiles.
async fn open_empty(f: &Fixture) {
    sign_in(f).await;
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    f.wait_for("document.getElementById('live-notice')?.dataset.notice === 'empty' && document.getElementById('live-page').dataset.motionFeed === 'synced'")
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_grid_with_no_cameras_shoots_at_every_width_and_theme() {
    grid_shots(COUNTS[0]).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_grid_with_one_camera_shoots_at_every_width_and_theme() {
    grid_shots(COUNTS[1]).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_grid_with_five_cameras_shoots_at_every_width_and_theme() {
    grid_shots(COUNTS[2]).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_grid_with_twelve_cameras_shoots_at_every_width_and_theme() {
    grid_shots(COUNTS[3]).await;
}
