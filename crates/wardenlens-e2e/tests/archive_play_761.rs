//! The Archive page plays recordings (task #761), through the real Leptos bundle in a real Chrome, the real recordings and clip
//! routes over a fake world's recordings (the committed synthetic fixture, 2 s per segment, hot and archive tier). Loopback
//! only, an ephemeral port (never 8080), no sleeps: every wait is a condition on the page.
//!
//! The recordings of `cam-sub` today (the world's start, 2026-01-15T12:00:00Z, the browser's zone UTC): run A a minute at
//! 11:30 and run B a minute at 11:50 (hot), run C a minute at 03:00 (archive). `cam-main` has a minute at 11:00 yesterday.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, Run, START_UNIX_MS, Session, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// Run A: a minute of recording at 11:30 (hot).
const A_START: i64 = START_UNIX_MS - 1_800_000;
/// Run C: a minute at 03:00 (archive).
const C_START: i64 = START_UNIX_MS - 32_400_000;
/// `cam-main`'s minute: 11:00 yesterday.
const Y_START: i64 = START_UNIX_MS - 25 * 3_600_000;

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        .with_recordings(
            "cam-sub",
            &[
                Run {
                    ago_ms: 1_800_000,
                    segments: 30,
                },
                Run {
                    ago_ms: 600_000,
                    segments: 30,
                },
            ],
        )
        .unwrap()
        .with_recordings(
            "cam-main",
            &[Run {
                ago_ms: 25 * 3_600_000,
                segments: 30,
            }],
        )
        .unwrap()
        .with_archive_recordings(
            "cam-sub",
            &[Run {
                ago_ms: 32_400_000,
                segments: 30,
            }],
        )
        .unwrap()
}

async fn start() -> Fixture {
    Fixture::start(world(), dist::load_default().unwrap())
        .await
        .unwrap()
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

async fn open_archive(f: &Fixture, width: u32) {
    f.open("/archive").await.unwrap();
    f.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
    f.wait_for("document.querySelector('#archive-timeline')?.dataset.recordings === 'ready'")
        .await
        .unwrap();
    f.set_view(width, Theme::Light).await.unwrap();
}

async fn attr(page: &Session, selector: &str, name: &str) -> serde_json::Value {
    page.evaluate(&format!(
        "document.querySelector({selector:?})?.dataset[{name:?}] ?? null"
    ))
    .await
    .unwrap()
}

/// The page position, `[x, y]`, of the time `ms` on the day's timeline drawing.
async fn point_at(page: &Session, ms: i64) -> (f64, f64) {
    let at = page
        .evaluate(&format!(
            "(() => {{ const t = document.querySelector('#archive-timeline'); const r = t.querySelector('.timeline-svg').getBoundingClientRect(); const a = Number(t.dataset.windowStart); const b = Number(t.dataset.windowEnd); return [r.left + ({ms} - a) / (b - a) * r.width, r.top + r.height / 2]; }})()"
        ))
        .await
        .unwrap();
    (at[0].as_f64().unwrap(), at[1].as_f64().unwrap())
}

/// One pixel of the day's timeline in milliseconds.
async fn ms_per_px(page: &Session) -> f64 {
    page.evaluate(
        "(() => { const t = document.querySelector('#archive-timeline'); return (Number(t.dataset.windowEnd) - Number(t.dataset.windowStart)) / t.querySelector('.timeline-svg').getBoundingClientRect().width; })()",
    )
    .await
    .unwrap()
    .as_f64()
    .unwrap()
}

async fn mouse(page: &Session, kind: &str, x: f64, y: f64, buttons: u32) {
    page.send(
        "Input.dispatchMouseEvent",
        json!({ "type": kind, "x": x, "y": y, "button": if kind == "mouseMoved" && buttons == 0 { "none" } else { "left" }, "buttons": buttons, "clickCount": 1 }),
    )
    .await
    .unwrap();
}

/// A mouse click on the timeline at the time `ms`.
async fn click_timeline_at(page: &Session, ms: i64) {
    let (x, y) = point_at(page, ms).await;
    mouse(page, "mouseMoved", x, y, 0).await;
    mouse(page, "mousePressed", x, y, 1).await;
    mouse(page, "mouseReleased", x, y, 0).await;
}

/// Drags the pointer on the timeline from the time `from_ms` to `to_ms`, with a move between.
async fn drag(page: &Session, from_ms: i64, to_ms: i64) {
    let (x1, y) = point_at(page, from_ms).await;
    let (x2, _) = point_at(page, to_ms).await;
    mouse(page, "mouseMoved", x1, y, 0).await;
    mouse(page, "mousePressed", x1, y, 1).await;
    mouse(page, "mouseMoved", f64::midpoint(x1, x2), y, 1).await;
    mouse(page, "mouseMoved", x2, y, 1).await;
    mouse(page, "mouseReleased", x2, y, 0).await;
}

async fn press(page: &Session, key: &str, code: &str, vk: u32) {
    for kind in ["keyDown", "keyUp"] {
        page.send(
            "Input.dispatchKeyEvent",
            json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk }),
        )
        .await
        .unwrap();
    }
}

/// A condition that is true once the full-screen player is up on `camera` in recorded mode.
fn player_is_up(camera: &str) -> String {
    format!(
        "(() => {{ const p = document.querySelector('#live-full'); return !!p && p.dataset.view === 'recorded' && p.dataset.cameraId === {camera:?} && location.pathname === '/live/{camera}'; }})()"
    )
}

/// The `t` of the address.
async fn address_time(page: &Session) -> i64 {
    page.evaluate("Number(new URLSearchParams(location.search).get('t'))")
        .await
        .unwrap()
        .as_i64()
        .unwrap()
}

/// Waits until the player's `<video>` is playing recorded media: it has data and its position advances. The advance is
/// judged across calls of the (polled) condition, never by a sleep.
async fn wait_plays(page: &Session) {
    page.wait_for(
        r"(() => {
  const v = document.querySelector('#live-full-video');
  if (!v) return false;
  const st = (window.__plays ??= { last: null, advanced: false, ready: 0, hooked: false });
  if (!st.hooked) {
    st.hooked = true;
    v.addEventListener('seeking', () => { st.last = null; });
    v.addEventListener('seeked', () => { st.last = null; });
  }
  st.ready = Math.max(st.ready, v.readyState);
  if (v.readyState >= 2 && !v.seeking && !v.paused) {
    if (st.last === null) st.last = v.currentTime;
    else if (v.currentTime > st.last + 0.02) st.advanced = true;
  }
  return st.ready >= 2 && st.advanced && v.src.startsWith('blob:');
})()",
    )
    .await
    .unwrap();
}

/// Criterion 1: a click on a hot-tier stretch of the timeline opens the player for that camera at the time under the pointer,
/// and the recorded media plays.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_click_on_a_hot_span_opens_the_player_there_and_the_recording_plays() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            assert_eq!(attr(&page, "#archive-page", "cameraId").await, "cam-sub");
            let px = ms_per_px(&page).await;
            let want = A_START + 30_000;
            click_timeline_at(&page, want).await;
            page.wait_for(&player_is_up("cam-sub")).await.unwrap();
            let t = address_time(&page).await;
            let off = f64::from(i32::try_from(t - want).unwrap());
            assert!(
                off.abs() <= 2.0 * px + 1_000.0,
                "the player opened at {t}, the pointer was at {want} ({px} ms per pixel)"
            );
            wait_plays(&page).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 2: a click on an archive-tier stretch of the list opens the player at its start, the badge stays, and it plays.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_click_on_an_archive_stretch_of_the_list_opens_the_player_at_its_start() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            // The list keeps its badge, and each stretch is a link named for its camera and local start.
            assert_eq!(
                page.evaluate("document.querySelectorAll('#archive-spans li[data-tier=\"archive\"] .tier-badge').length")
                    .await
                    .unwrap(),
                1
            );
            let name = page
                .evaluate("document.querySelector('#archive-spans li[data-tier=\"archive\"] a.archive-play').getAttribute('aria-label')")
                .await
                .unwrap();
            assert_eq!(name, "Play Front door from 03:00:00");
            assert_eq!(
                page.evaluate("(() => { const r = document.querySelector('#archive-spans li[data-tier=\"archive\"] a.archive-play').getBoundingClientRect(); return r.height >= 44; })()")
                    .await
                    .unwrap(),
                true,
                "a 44 px touch target"
            );
            click(
                &page,
                f.browser().layers(),
                "#archive-spans li[data-tier='archive'] a.archive-play",
            )
            .await;
            page.wait_for(&player_is_up("cam-sub")).await.unwrap();
            assert_eq!(address_time(&page).await, C_START);
            wait_plays(&page).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 3: a drag (a mouse that moves three pixels or more, along the timeline or across it) selects and never opens the
/// player, and Export still downloads. (A twitch of one or two pixels is a click: `a_one_pixel_mouse_twitch_on_a_stretch_opens_the_player`.)
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_drag_selects_and_never_opens_the_player_and_export_still_downloads() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            // A drag that starts on the stretch and ends on it: a selection, and no player. (Eleven minutes is about seven pixels of a
            // day: well past the mouse's two-pixel click tolerance.)
            drag(&page, A_START - 60_000, A_START + 10 * 60_000).await;
            page.wait_for("!!document.querySelector('#archive-timeline')?.dataset.selectionFrom")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("[location.pathname, !!document.querySelector('#live-full')]")
                    .await
                    .unwrap(),
                json!(["/archive", false])
            );
            page.send("Page.setDownloadBehavior", json!({ "behavior": "deny" }))
                .await
                .unwrap();
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.saved === '1'")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("[location.pathname, !!document.querySelector('#live-full')]")
                    .await
                    .unwrap(),
                json!(["/archive", false]),
                "the export did not open the player"
            );
            // A press that goes 40 px along the timeline and comes back is a drag, too: nothing opens.
            let (x, y) = point_at(&page, A_START + 30_000).await;
            mouse(&page, "mouseMoved", x, y, 0).await;
            mouse(&page, "mousePressed", x, y, 1).await;
            mouse(&page, "mouseMoved", x + 40.0, y, 1).await;
            mouse(&page, "mouseMoved", x, y, 1).await;
            mouse(&page, "mouseReleased", x, y, 0).await;
            // A press that goes 60 px down off the timeline's rows and is released back on the stretch is a drag as well.
            mouse(&page, "mouseMoved", x, y, 0).await;
            mouse(&page, "mousePressed", x, y, 1).await;
            mouse(&page, "mouseMoved", x, y + 60.0, 1).await;
            mouse(&page, "mouseMoved", x, y, 1).await;
            mouse(&page, "mouseReleased", x, y, 0).await;
            assert_eq!(
                page.evaluate("[location.pathname, !!document.querySelector('#live-full')]")
                    .await
                    .unwrap(),
                json!(["/archive", false]),
                "a press that left the rows and came back is a drag"
            );
            // One more, a plain click on the stretch, is the proof that the page was still listening and is a click.
            click_timeline_at(&page, A_START + 30_000).await;
            page.wait_for(&player_is_up("cam-sub")).await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A click that jitters by one pixel, or two, is still a click and opens the player; three pixels is a drag and does not (the
/// controller's ruling on #761 r2). The pointer moves with the button down, by whole pixels.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_one_pixel_mouse_twitch_on_a_stretch_opens_the_player() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            let (x, y) = point_at(&page, A_START + 30_000).await;
            let px = ms_per_px(&page).await;
            // Three pixels is a drag: nothing opens (a selection is made instead).
            mouse(&page, "mouseMoved", x, y, 0).await;
            mouse(&page, "mousePressed", x, y, 1).await;
            mouse(&page, "mouseMoved", x + 3.0, y, 1).await;
            mouse(&page, "mouseReleased", x + 3.0, y, 0).await;
            page.wait_for("!!document.querySelector('#archive-timeline')?.dataset.selectionFrom")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("[location.pathname, !!document.querySelector('#live-full')]")
                    .await
                    .unwrap(),
                json!(["/archive", false]),
                "three pixels is a drag"
            );
            // Two pixels across, then one pixel along: both are clicks and the second opens the player.
            mouse(&page, "mouseMoved", x, y, 0).await;
            mouse(&page, "mousePressed", x, y, 1).await;
            mouse(&page, "mouseMoved", x, y + 2.0, 1).await;
            mouse(&page, "mouseMoved", x + 1.0, y + 1.0, 1).await;
            mouse(&page, "mouseReleased", x + 1.0, y + 1.0, 0).await;
            page.wait_for(&player_is_up("cam-sub")).await.unwrap();
            let t = address_time(&page).await;
            let off = f64::from(i32::try_from(t - (A_START + 30_000)).unwrap());
            assert!(
                off.abs() <= 2.0 * px + 1_000.0,
                "the player opened at {t}, the press was at {} ({px} ms per pixel)",
                A_START + 30_000
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Leaving the player by the navigation (not by closing it) forgets the way back: the next visit to Archive starts at the
/// first camera and today, not at the camera and day the player was opened from.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn leaving_the_player_by_the_navigation_forgets_the_way_back() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            page.evaluate(
                "(() => { const s = document.querySelector('#archive-camera'); s.value = 'cam-main'; s.dispatchEvent(new Event('change', { bubbles: true })); return s.value; })()",
            )
            .await
            .unwrap();
            page.wait_for("document.querySelector('#archive-page').dataset.cameraId === 'cam-main'")
                .await
                .unwrap();
            page.evaluate(
                "(() => { document.querySelector('.archive-day[data-date=\"2026-01-14\"]').click(); return true; })()",
            )
            .await
            .unwrap();
            page.wait_for(
                "document.querySelector('#archive-page').dataset.day === '2026-01-14' && document.querySelector('#archive-timeline').dataset.recordings === 'ready' && document.querySelector('#archive-timeline').dataset.spans === '1'",
            )
            .await
            .unwrap();
            click(&page, f.browser().layers(), "#archive-spans li a.archive-play").await;
            page.wait_for(&player_is_up("cam-main")).await.unwrap();
            // Away by the navigation: Recent, then Archive.
            page.evaluate("(() => { document.querySelector('.nav a[href=\"/recent\"]').click(); return true; })()")
                .await
                .unwrap();
            page.wait_for("location.pathname === '/recent'").await.unwrap();
            page.evaluate("(() => { document.querySelector('.nav a[href=\"/archive\"]').click(); return true; })()")
                .await
                .unwrap();
            page.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
            page.wait_for("document.querySelector('#archive-timeline')?.dataset.recordings === 'ready'")
                .await
                .unwrap();
            assert_eq!(attr(&page, "#archive-page", "cameraId").await, "cam-sub");
            assert_eq!(
                attr(&page, "#archive-page", "day").await,
                "2026-01-15",
                "today, not the day the player was opened from"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A click in a gap plays nothing and selects nothing.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_click_in_a_gap_opens_nothing() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            click_timeline_at(&page, START_UNIX_MS - 6 * 3_600_000).await;
            // The page has handled the press when the selection's cursor is drawn (the press set it).
            page.wait_for("document.querySelectorAll('.timeline-cursor').length === 1")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("[location.pathname, !!document.querySelector('#live-full'), !!document.querySelector('#archive-timeline').dataset.selectionFrom]")
                    .await
                    .unwrap(),
                json!(["/archive", false, false])
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 4: closing the player returns to the Archive page with the same camera, the same (earlier) day and the scroll.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn closing_the_player_returns_to_the_same_camera_day_and_scroll() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            // A phone's width: the page is longer than the window, so there is a scroll to keep.
            open_archive(f, 360).await;
            let page = f.page();
            // The other camera, yesterday.
            page.evaluate(
                "(() => { const s = document.querySelector('#archive-camera'); s.value = 'cam-main'; s.dispatchEvent(new Event('change', { bubbles: true })); return s.value; })()",
            )
            .await
            .unwrap();
            page.wait_for("document.querySelector('#archive-page').dataset.cameraId === 'cam-main'")
                .await
                .unwrap();
            page.evaluate(
                "(() => { document.querySelector('.archive-day[data-date=\"2026-01-14\"]').click(); return true; })()",
            )
            .await
            .unwrap();
            page.wait_for(
                "document.querySelector('#archive-page').dataset.day === '2026-01-14' && document.querySelector('#archive-timeline').dataset.recordings === 'ready' && document.querySelector('#archive-timeline').dataset.spans === '1'",
            )
            .await
            .unwrap();
            let scrolled = page
                .evaluate("(() => { window.scrollTo(0, 150); return window.scrollY; })()")
                .await
                .unwrap()
                .as_i64()
                .unwrap();
            assert!(scrolled > 0, "the page must be longer than the window ({scrolled})");
            click(
                &page,
                f.browser().layers(),
                "#archive-spans li a.archive-play",
            )
            .await;
            page.wait_for(&player_is_up("cam-main")).await.unwrap();
            assert_eq!(address_time(&page).await, Y_START);
            click(&page, f.browser().layers(), "#live-full-close").await;
            page.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
            page.wait_for(
                "location.pathname === '/archive/cam-main' && document.querySelector('#archive-timeline')?.dataset.recordings === 'ready' && document.querySelector('#archive-timeline').dataset.spans === '1'",
            )
            .await
            .unwrap();
            assert_eq!(attr(&page, "#archive-page", "cameraId").await, "cam-main");
            assert_eq!(attr(&page, "#archive-page", "day").await, "2026-01-14");
            assert_eq!(
                page.evaluate("document.querySelector('#archive-camera').value").await.unwrap(),
                "cam-main"
            );
            page.wait_for(&format!("Math.abs(window.scrollY - {scrolled}) <= 1")).await.unwrap();
            // One more round, to the same stretch from the timeline this time, to the Escape key.
            let (x, y) = point_at(&page, Y_START + 30_000).await;
            mouse(&page, "mouseMoved", x, y, 0).await;
            mouse(&page, "mousePressed", x, y, 1).await;
            mouse(&page, "mouseReleased", x, y, 0).await;
            page.wait_for(&player_is_up("cam-main")).await.unwrap();
            press(&page, "Escape", "Escape", 27).await;
            page.wait_for(
                "location.pathname === '/archive/cam-main' && document.querySelector('#archive-timeline')?.dataset.recordings === 'ready' && document.querySelector('#archive-timeline').dataset.spans === '1'",
            )
            .await
            .unwrap();
            assert_eq!(attr(&page, "#archive-page", "cameraId").await, "cam-main");
            assert_eq!(attr(&page, "#archive-page", "day").await, "2026-01-14");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 5: Tab reaches a stretch of the list (a link with its name), and Enter opens the player at its start.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn tab_reaches_a_stretch_and_enter_opens_the_player() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            // Real Tab presses, from the top of the page, until a stretch's link has the focus (the page has under 40 tab stops).
            let mut reached = false;
            for _ in 0..40 {
                press(&page, "Tab", "Tab", 9).await;
                if page
                    .evaluate("document.activeElement?.classList.contains('archive-play') === true")
                    .await
                    .unwrap()
                    == true
                {
                    reached = true;
                    break;
                }
            }
            assert!(reached, "Tab never reached a stretch of the list");
            // The first stretch in tab order is the earliest: the archive one at 03:00.
            assert_eq!(
                page.evaluate("document.activeElement.getAttribute('aria-label')")
                    .await
                    .unwrap(),
                "Play Front door from 03:00:00"
            );
            press(&page, "Enter", "Enter", 13).await;
            page.wait_for(&player_is_up("cam-sub")).await.unwrap();
            assert_eq!(address_time(&page).await, C_START);
            wait_plays(&page).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A tap (touch) on a stretch opens the player; a touch that is taken over by the browser (`pointercancel`, a scroll) does not.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_tap_opens_the_player_and_a_cancelled_touch_does_not() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f, 1280).await;
            let page = f.page();
            page.send("Emulation.setTouchEmulationEnabled", json!({ "enabled": true, "maxTouchPoints": 1 }))
                .await
                .unwrap();
            let (x, y) = point_at(&page, A_START + 30_000).await;
            // A touch that the browser cancels: a pointercancel with no pointerup.
            page.send("Input.dispatchTouchEvent", json!({ "type": "touchStart", "touchPoints": [{ "x": x, "y": y }] }))
                .await
                .unwrap();
            page.wait_for("document.querySelectorAll('.timeline-cursor').length === 1")
                .await
                .unwrap();
            page.send("Input.dispatchTouchEvent", json!({ "type": "touchCancel", "touchPoints": [] }))
                .await
                .unwrap();
            page.wait_for("document.querySelectorAll('.timeline-cursor').length === 0 && !document.querySelector('#archive-timeline').dataset.selectionFrom")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("[location.pathname, !!document.querySelector('#live-full')]").await.unwrap(),
                json!(["/archive", false])
            );
            // A tap that drifts a few pixels (inside a finger's slop, outside a mouse's) is still a tap.
            page.send("Input.dispatchTouchEvent", json!({ "type": "touchStart", "touchPoints": [{ "x": x, "y": y }] }))
                .await
                .unwrap();
            page.send("Input.dispatchTouchEvent", json!({ "type": "touchMove", "touchPoints": [{ "x": x + 6.0, "y": y }] }))
                .await
                .unwrap();
            page.send("Input.dispatchTouchEvent", json!({ "type": "touchEnd", "touchPoints": [] }))
                .await
                .unwrap();
            page.wait_for(&player_is_up("cam-sub")).await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
