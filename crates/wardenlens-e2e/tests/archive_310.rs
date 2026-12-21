//! The Archive page (task #310), through the real Leptos bundle in a real Chrome, the real `wardenlens-api` recordings and clip
//! routes over a fake world's recordings (the committed synthetic fixture, 2 s per segment), hot and archive tier. Loopback
//! only, an ephemeral port (never 8080), no sleeps: every wait is a condition on the page.
//!
//! The recordings of `cam-sub` today (the world's start, 2026-01-15T12:00:00Z, the browser's zone UTC): run A a minute at
//! 11:30, run B a minute at 11:50 (both hot), run C a minute at 03:00 on the archive tier.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    ClipRequest, Fixture, Run, START_UNIX_MS, Session, Theme, World, dist, password,
};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// Run A: a minute of recording at 11:30 (hot).
const A_START: i64 = START_UNIX_MS - 1_800_000;
/// Run C: a minute at 03:00 (archive).
const C_START: i64 = START_UNIX_MS - 32_400_000;
/// The start of today (UTC).
const DAY_START: i64 = START_UNIX_MS - 12 * 3_600_000;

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

/// Opens the Archive page and waits for the first day to have been read.
async fn open_archive(f: &Fixture) {
    f.open("/archive").await.unwrap();
    f.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
    f.wait_for("document.querySelector('#archive-timeline')?.dataset.recordings === 'ready'")
        .await
        .unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
}

async fn attr(page: &Session, selector: &str, name: &str) -> serde_json::Value {
    page.evaluate(&format!(
        "document.querySelector({selector:?})?.dataset[{name:?}] ?? null"
    ))
    .await
    .unwrap()
}

async fn count(page: &Session, selector: &str) -> u64 {
    page.evaluate(&format!("document.querySelectorAll({selector:?}).length"))
        .await
        .unwrap()
        .as_u64()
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

/// Drags the pointer on the timeline from the time `from_ms` to `to_ms`, with a move between. The move between goes 40 px away
/// first: a mouse that stays within two pixels of where it went down is a click (#761), and the ranges these tests pick are two
/// pixels wide or less at 1280 px (123 s a pixel). The selection is the one the pointer's final position makes, whatever way it
/// took, so each range is the one a plain drag from `from_ms` to `to_ms` picked.
async fn drag(page: &Session, from_ms: i64, to_ms: i64) {
    let (x1, y) = point_at(page, from_ms).await;
    let (x2, _) = point_at(page, to_ms).await;
    mouse(page, "mouseMoved", x1, y, 0).await;
    mouse(page, "mousePressed", x1, y, 1).await;
    mouse(page, "mouseMoved", x1 + 40.0, y, 1).await;
    mouse(page, "mouseMoved", x2, y, 1).await;
    mouse(page, "mouseReleased", x2, y, 0).await;
}

async fn selection(page: &Session) -> Option<(i64, i64)> {
    let from = attr(page, "#archive-timeline", "selectionFrom").await;
    let to = attr(page, "#archive-timeline", "selectionTo").await;
    Some((from.as_str()?.parse().ok()?, to.as_str()?.parse().ok()?))
}

async fn wait_selected(page: &Session) -> (i64, i64) {
    page.wait_for("!!document.querySelector('#archive-timeline').dataset.selectionFrom")
        .await
        .unwrap();
    selection(page).await.unwrap()
}

fn clip_requests(f: &Fixture) -> Vec<ClipRequest> {
    f.world().clip_requests()
}

async fn press(page: &Session, key: &str, code: &str, vk: u32, modifiers: u32) {
    for kind in ["keyDown", "keyUp"] {
        page.send(
            "Input.dispatchKeyEvent",
            json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers }),
        )
        .await
        .unwrap();
    }
}

/// Criterion 2: dragging over run A and pressing Export issues exactly one clip request, for the range the page shows as
/// selected (within a pixel of where the pointer was), with `download=1`; the browser is handed the file.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn selecting_a_range_issues_one_clip_request_with_that_range_and_download_1() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            assert_eq!(attr(&page, "#archive-page", "day").await, "2026-01-15");
            assert_eq!(attr(&page, "#archive-page", "cameraId").await, "cam-sub");
            assert_eq!(attr(&page, "#archive-timeline", "spans").await, "3");
            assert!(
                clip_requests(f).is_empty(),
                "nothing is asked for before the user chooses"
            );
            assert_eq!(
                page.evaluate("document.querySelector('#archive-export').disabled")
                    .await
                    .unwrap(),
                true
            );
            let px = ms_per_px(&page).await;

            let (want_from, want_to) = (A_START - 60_000, A_START + 3 * 60_000);
            drag(&page, want_from, want_to).await;
            let (from, to) = wait_selected(&page).await;
            let (off_from, off_to) = (
                f64::from(i32::try_from(from - want_from).unwrap()),
                f64::from(i32::try_from(to - want_to).unwrap()),
            );
            assert!(
                off_from.abs() <= 1.5 * px + 500.0,
                "from {from} is {off_from} ms from the pointer ({px} ms per pixel)"
            );
            assert!(
                off_to.abs() <= 1.5 * px + 500.0,
                "to {to} is {off_to} ms from the pointer ({px} ms per pixel)"
            );
            assert_eq!(
                attr(&page, "#archive-timeline", "selectionCapped").await,
                "false"
            );
            assert_eq!(count(&page, ".timeline-selection").await, 1);
            assert_eq!(from % 1000, 0, "whole seconds");
            assert!(clip_requests(f).is_empty(), "selecting asks for nothing");
            assert_eq!(
                page.evaluate("document.querySelector('#archive-export').disabled")
                    .await
                    .unwrap(),
                false
            );

            // The browser must not write the file anywhere: the download is refused after the request was made.
            page.send("Page.setDownloadBehavior", json!({ "behavior": "deny" }))
                .await
                .unwrap();
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.saved === '1'")
                .await
                .unwrap();
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 1, "one clip request: {asked:?}");
            assert_eq!(asked[0].camera, "cam-sub");
            assert!(asked[0].download, "download=1");
            assert_eq!(
                (asked[0].from_ms, asked[0].to_ms),
                (from, to),
                "the range the page shows as selected"
            );
            assert_eq!(
                attr(&page, "#archive-export-notice", "exportState").await,
                "none"
            );
            assert_eq!(
                page.evaluate("document.querySelector('#archive-export').disabled")
                    .await
                    .unwrap(),
                false
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A drag longer than the server's cap is held at it, the page says so, and the request is exactly the cap long.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_range_over_the_cap_is_held_at_it_with_a_notice_and_asked_for_at_the_cap() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            assert_eq!(
                page.evaluate("document.querySelector('.archive-capped').hidden")
                    .await
                    .unwrap(),
                true
            );
            // The pointer goes down and moves far, and is still down: the range follows it live, already held at the cap.
            let (x1, y) = point_at(&page, A_START - 60_000).await;
            let (x2, _) = point_at(&page, A_START + 20 * 60_000).await;
            mouse(&page, "mouseMoved", x1, y, 0).await;
            mouse(&page, "mousePressed", x1, y, 1).await;
            mouse(&page, "mouseMoved", x2, y, 1).await;
            page.wait_for(
                "document.querySelector('#archive-timeline').dataset.selectionCapped === 'true'",
            )
            .await
            .unwrap();
            assert_eq!(
                count(&page, ".timeline-selection").await,
                1,
                "drawn while dragging"
            );
            mouse(&page, "mouseReleased", x2, y, 0).await;
            let (from, to) = wait_selected(&page).await;
            assert_eq!(to - from, 300_000, "held at the server's cap");
            assert_eq!(
                attr(&page, "#archive-timeline", "selectionCapped").await,
                "true"
            );
            assert_eq!(
                page.evaluate("document.querySelector('.archive-capped').hidden")
                    .await
                    .unwrap(),
                false
            );
            page.send("Page.setDownloadBehavior", json!({ "behavior": "deny" }))
                .await
                .unwrap();
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.saved === '1'")
                .await
                .unwrap();
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 1, "{asked:?}");
            assert_eq!(asked[0].to_ms - asked[0].from_ms, 300_000);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 3: the archive-tier span has the badge (and only it), and an export over it while the archive is unavailable
/// shows the 503 state, is not asked again, and leaves a hot export working.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn archive_spans_show_the_tier_badge_and_an_unavailable_archive_shows_the_503_state() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            // Three stretches, listed with their tier; the badge is on the archive one only.
            assert_eq!(count(&page, "#archive-spans li").await, 3);
            assert_eq!(count(&page, "#archive-spans li[data-tier='hot']").await, 2);
            assert_eq!(count(&page, "#archive-spans li[data-tier='archive']").await, 1);
            assert_eq!(count(&page, ".tier-badge").await, 1);
            assert_eq!(count(&page, "#archive-spans li[data-tier='archive'] .tier-badge[data-tier='archive']").await, 1);
            assert_eq!(count(&page, "#archive-spans li[data-tier='hot'] .tier-badge").await, 0);
            assert_eq!(
                page.evaluate("document.querySelector('.tier-badge').textContent").await.unwrap(),
                "Archive"
            );
            // The drawing marks the tiers apart: two hot rectangles, one archive.
            assert_eq!(count(&page, ".timeline-span[data-tier='hot']").await, 2);
            assert_eq!(count(&page, ".timeline-span[data-tier='archive']").await, 1);
            assert_eq!(attr(&page, "#archive-notice", "notice").await, "none");

            page.send("Page.setDownloadBehavior", json!({ "behavior": "deny" })).await.unwrap();
            // The archive is up: its clip is served.
            drag(&page, C_START - 60_000, C_START + 3 * 60_000).await;
            wait_selected(&page).await;
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.saved === '1'").await.unwrap();
            assert_eq!(clip_requests(f).len(), 1);

            // The archive goes away: the same export is the 503 state, and it is asked for once.
            f.world().set_archive_available(false);
            drag(&page, C_START - 60_000, C_START + 3 * 60_000).await;
            wait_selected(&page).await;
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.exportState === 'archive-unavailable'").await.unwrap();
            assert_eq!(page.evaluate("document.querySelector('#archive-export-notice').hidden").await.unwrap(), false);
            let text = page.evaluate("document.querySelector('#archive-export-notice').textContent").await.unwrap();
            assert!(text.as_str().unwrap().contains("archive is not available"), "{text}");
            assert_eq!(attr(&page, "#archive-export-notice", "saved").await, "1", "nothing was saved");
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 2, "the 503 is final, not asked again: {asked:?}");
            assert!(asked[1].from_ms >= C_START - 60_000 - 200_000 && asked[1].to_ms <= C_START + 4 * 60_000 + 200_000);

            // A hot range is not the archive's problem.
            drag(&page, A_START - 60_000, A_START + 3 * 60_000).await;
            wait_selected(&page).await;
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.saved === '2'").await.unwrap();
            assert_eq!(attr(&page, "#archive-export-notice", "exportState").await, "none");
            assert_eq!(clip_requests(f).len(), 3);

            // The archive comes back: the export works again.
            f.world().set_archive_available(true);
            drag(&page, C_START - 60_000, C_START + 3 * 60_000).await;
            wait_selected(&page).await;
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.saved === '3'").await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The calendar picks the day (the listing is asked for exactly that local day), the month arrows page, today is the last
/// month, and the camera select changes whose recordings are shown.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_calendar_and_the_camera_pick_what_the_timeline_shows() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            assert_eq!(attr(&page, "#archive-calendar", "month").await, "2026-01");
            assert_eq!(page.evaluate("document.querySelector('#archive-next-month').disabled").await.unwrap(), true, "no month after today's");
            assert_eq!(page.evaluate("document.querySelector(\".archive-day[data-date='2026-01-16']\").disabled").await.unwrap(), true, "tomorrow");
            assert_eq!(page.evaluate("document.querySelector(\".archive-day[data-date='2026-01-15']\").getAttribute('aria-current')").await.unwrap(), "date");
            assert_eq!(page.evaluate("document.querySelector(\".archive-day[data-date='2026-01-15']\").getAttribute('aria-pressed')").await.unwrap(), "true");
            assert_eq!(attr(&page, "#archive-page", "dayStart").await, DAY_START.to_string());
            assert_eq!(attr(&page, "#archive-page", "dayEnd").await, (DAY_START + 86_400_000).to_string());

            // Yesterday: nothing recorded.
            click(&page, f.browser().layers(), ".archive-day[data-date='2026-01-14']").await;
            page.wait_for("document.querySelector('#archive-page').dataset.day === '2026-01-14' && document.querySelector('#archive-timeline').dataset.recordings === 'ready'").await.unwrap();
            assert_eq!(attr(&page, "#archive-notice", "notice").await, "empty");
            assert_eq!(attr(&page, "#archive-timeline", "spans").await, "0");
            let listings: Vec<String> = f
                .world()
                .requests()
                .into_iter()
                .filter(|r| r.starts_with("/api/v1/recordings?"))
                .map(|r| r.replace("%3A", ":"))
                .collect();
            let last = listings.last().unwrap();
            assert!(last.contains("camera=cam-sub"), "{last}");
            assert!(last.contains("from=2026-01-14T00:00:00.000Z"), "{last}");
            assert!(last.contains("to=2026-01-15T00:00:00.000Z"), "{last}");

            // The month before.
            click(&page, f.browser().layers(), "#archive-prev-month").await;
            page.wait_for("document.querySelector('#archive-calendar').dataset.month === '2025-12'").await.unwrap();
            assert_eq!(page.evaluate("document.querySelector('#archive-next-month').disabled").await.unwrap(), false);
            click(&page, f.browser().layers(), "#archive-next-month").await;
            page.wait_for("document.querySelector('#archive-calendar').dataset.month === '2026-01'").await.unwrap();

            // The other camera has none of it.
            click(&page, f.browser().layers(), ".archive-day[data-date='2026-01-15']").await;
            page.wait_for("document.querySelector('#archive-page').dataset.day === '2026-01-15' && document.querySelector('#archive-timeline').dataset.spans === '3'").await.unwrap();
            page.evaluate("(() => { const s = document.querySelector('#archive-camera'); s.value = 'cam-main'; s.dispatchEvent(new Event('change', { bubbles: true })); return true; })()")
                .await
                .unwrap();
            page.wait_for("document.querySelector('#archive-page').dataset.cameraId === 'cam-main' && document.querySelector('#archive-timeline').dataset.recordings === 'ready' && document.querySelector('#archive-timeline').dataset.spans === '0'").await.unwrap();
            assert_eq!(attr(&page, "#archive-notice", "notice").await, "empty");
            let last = f
                .world()
                .requests()
                .into_iter()
                .rfind(|r| r.starts_with("/api/v1/recordings?"))
                .unwrap();
            assert!(last.contains("camera=cam-main"), "{last}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The keyboard selects too: Shift and the arrow keys grow a range from the cursor, a plain arrow drops it, Escape clears it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_keyboard_selects_a_range_and_escape_clears_it() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            page.evaluate("document.querySelector('#archive-timeline').focus()")
                .await
                .unwrap();
            // The cursor starts at the first recorded stretch (run C); three minutes with Shift.
            for _ in 0..3 {
                press(&page, "ArrowRight", "ArrowRight", 39, 8).await;
            }
            page.wait_for("!!document.querySelector('#archive-timeline').dataset.selectionFrom")
                .await
                .unwrap();
            page.wait_for(&format!(
                "document.querySelector('#archive-timeline').dataset.selectionTo === '{}'",
                C_START + 180_000
            ))
            .await
            .unwrap();
            assert_eq!(selection(&page).await, Some((C_START, C_START + 180_000)));
            // A plain arrow moves the cursor and drops the range.
            press(&page, "ArrowRight", "ArrowRight", 39, 0).await;
            page.wait_for("!document.querySelector('#archive-timeline').dataset.selectionFrom")
                .await
                .unwrap();
            // Again, then Escape.
            press(&page, "ArrowRight", "ArrowRight", 39, 8).await;
            page.wait_for("!!document.querySelector('#archive-timeline').dataset.selectionFrom")
                .await
                .unwrap();
            press(&page, "Escape", "Escape", 27, 0).await;
            page.wait_for("!document.querySelector('#archive-timeline').dataset.selectionFrom")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("document.querySelector('#archive-export').disabled")
                    .await
                    .unwrap(),
                true
            );
            assert_eq!(clip_requests(f).len(), 0);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The browser's own zone is the viewer's: in Helsinki the day of the autumn change (2025-10-26) is 25 hours long, from
/// 2025-10-25T21:00:00Z to 2025-10-26T22:00:00Z, which is the pure function's answer (`day.rs`, native tests) read from the
/// browser's `Date`.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_day_follows_the_browsers_zone_across_a_summer_time_change() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            let page = f.page();
            page.send(
                "Emulation.setTimezoneOverride",
                json!({ "timezoneId": "Europe/Helsinki" }),
            )
            .await
            .unwrap();
            open_archive(f).await;
            // Today, 14:00 local: the day of 2026-01-15 is 24 hours from 2026-01-14T22:00Z.
            assert_eq!(attr(&page, "#archive-page", "zone").await, "UTC+02:00");
            assert_eq!(
                attr(&page, "#archive-page", "dayStart").await,
                (DAY_START - 2 * 3_600_000).to_string()
            );
            for _ in 0..3 {
                click(&page, f.browser().layers(), "#archive-prev-month").await;
            }
            page.wait_for(
                "document.querySelector('#archive-calendar').dataset.month === '2025-10'",
            )
            .await
            .unwrap();
            click(
                &page,
                f.browser().layers(),
                ".archive-day[data-date='2025-10-26']",
            )
            .await;
            page.wait_for("document.querySelector('#archive-page').dataset.day === '2025-10-26'")
                .await
                .unwrap();
            assert_eq!(
                attr(&page, "#archive-page", "zone").await,
                "UTC+03:00, then UTC+02:00"
            );
            // 2025-10-25T21:00:00Z and 2025-10-26T22:00:00Z.
            assert_eq!(
                attr(&page, "#archive-page", "dayStart").await,
                "1761426000000"
            );
            assert_eq!(
                attr(&page, "#archive-page", "dayEnd").await,
                "1761516000000"
            );
            assert_eq!(1_761_516_000_000_i64 - 1_761_426_000_000, 25 * 3_600_000);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The first day shown is the viewer's local day, not the UTC day: at the world's start (12:00 UTC) it is already 2026-01-16
/// at UTC+14, and that day is 24 hours from 2026-01-15T10:00:00Z.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_first_day_shown_is_the_local_day() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            let page = f.page();
            page.send("Emulation.setTimezoneOverride", json!({ "timezoneId": "Pacific/Kiritimati" }))
                .await
                .unwrap();
            open_archive(f).await;
            assert_eq!(attr(&page, "#archive-page", "zone").await, "UTC+14:00");
            assert_eq!(attr(&page, "#archive-page", "day").await, "2026-01-16");
            assert_eq!(attr(&page, "#archive-page", "dayStart").await, (START_UNIX_MS - 2 * 3_600_000).to_string());
            assert_eq!(attr(&page, "#archive-calendar", "month").await, "2026-01");
            assert_eq!(page.evaluate("document.querySelector(\".archive-day[data-date='2026-01-16']\").getAttribute('aria-current')").await.unwrap(), "date");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The Archive page at 360, 768, 1280, 1920 and 2560 px, light and dark, each compared with its committed baseline
/// (`archive.<width>.<theme>`, ADR 0011 sections 6 and 7): today with the three stretches (the archive one in its own colour
/// and badge) and a range picked over run A. `WARDENLENS_BLESS=1` writes a baseline whose comparison failed (refused in CI).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_archive_page_shots_at_every_width_and_theme() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            drag(&page, A_START - 60_000, A_START + 3 * 60_000).await;
            wait_selected(&page).await;
            let baselines = f.baselines().unwrap();
            f.matrix("archive", &baselines, async |f, width, _theme| {
                // The layout is read from the DOM too, so a baseline blessed with the wrong one cannot pass quietly: nothing
                // overflows sideways, the calendar is beside the day at 768 px and over it below, the timeline is as wide as
                // its column, and every control is a touch target.
                let layout = f
                    .page()
                    .evaluate(&format!(
                        "(() => {{ const r = (s) => document.querySelector(s).getBoundingClientRect(); const cal = r('#archive-calendar'); const tl = r('#archive-timeline'); const panel = r('.archive-day-panel'); const sel = document.querySelector('#archive-timeline').dataset; return {{ noOverflow: document.documentElement.scrollWidth <= innerWidth && cal.right <= innerWidth + 0.5 && panel.right <= innerWidth + 0.5, arrangement: {width} >= 768 ? (cal.right <= panel.left + 0.5) : (cal.bottom <= panel.top + 0.5), timeline: tl.width > 200 && tl.height >= 40 && tl.left >= panel.left - 0.5 && tl.right <= panel.right + 0.5, picked: !!sel.selectionFrom && document.querySelectorAll('.timeline-selection').length === 1, tiers: document.querySelectorAll('.timeline-span[data-tier=archive]').length === 1 && document.querySelectorAll('.tier-badge').length === 1, targets: [...document.querySelectorAll('.archive-day, #archive-export, #archive-clear, #archive-camera, .archive-month-bar button')].every((b) => b.getBoundingClientRect().height >= 44), exportable: !document.querySelector('#archive-export').disabled }}; }})()"
                    ))
                    .await?;
                assert_eq!(
                    layout,
                    json!({ "noOverflow": true, "arrangement": true, "timeline": true, "picked": true, "tiers": true, "targets": true, "exportable": true }),
                    "the Archive page at {width} px"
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
    .expect("the test hung");
}

// ---- #597: the page's wiring for the export notice and the stale clock ------------------------------------------------

/// The archive goes away and a range over run C is exported: the page shows the archive-unavailable state.
async fn bring_up_archive_unavailable(f: &Fixture) {
    let page = f.page();
    f.world().set_archive_available(false);
    page.send("Page.setDownloadBehavior", json!({ "behavior": "deny" }))
        .await
        .unwrap();
    drag(&page, C_START - 60_000, C_START + 3 * 60_000).await;
    wait_selected(&page).await;
    click(&page, f.browser().layers(), "#archive-export").await;
    page.wait_for("document.querySelector('#archive-export-notice').dataset.exportState === 'archive-unavailable'")
        .await
        .unwrap();
}

async fn export_state(page: &Session) -> serde_json::Value {
    attr(page, "#archive-export-notice", "exportState").await
}

/// A new selection clears the last export's notice: a pointer press on the timeline does, and so does a Shift+Arrow key. An
/// export in flight keeps its own notice through both.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_new_selection_clears_the_export_notice_and_an_export_in_flight_keeps_its_own() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();

            // A pointer press on the timeline (in a gap between the stretches: a click on a stretch opens the player, #761).
            bring_up_archive_unavailable(f).await;
            let (x, y) = point_at(&page, START_UNIX_MS - 6 * 3_600_000).await;
            mouse(&page, "mouseMoved", x, y, 0).await;
            mouse(&page, "mousePressed", x, y, 1).await;
            mouse(&page, "mouseReleased", x, y, 0).await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.exportState === 'none'")
                .await
                .unwrap();

            // A Shift+Arrow key on the timeline (a range is selected, so the key changes it).
            bring_up_archive_unavailable(f).await;
            page.evaluate("document.querySelector('#archive-timeline').focus()").await.unwrap();
            assert_eq!(export_state(&page).await, "archive-unavailable", "focus alone keeps the notice");
            let before = selection(&page).await.unwrap();
            press(&page, "ArrowRight", "ArrowRight", 39, 8).await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.exportState === 'none'")
                .await
                .unwrap();
            assert_ne!(selection(&page).await.unwrap(), before, "the key changed the range");

            // An export in flight (the clip request never answers): neither a key nor a press takes its notice.
            f.world().set_archive_available(true);
            page.evaluate("(() => { const real = window.fetch.bind(window); window.fetch = (u, i) => String(u?.url ?? u).includes('/clip') ? new Promise(() => {}) : real(u, i); return true; })()")
                .await
                .unwrap();
            drag(&page, A_START - 60_000, A_START + 3 * 60_000).await;
            wait_selected(&page).await;
            click(&page, f.browser().layers(), "#archive-export").await;
            page.wait_for("document.querySelector('#archive-export-notice').dataset.exportState === 'loading'")
                .await
                .unwrap();
            page.evaluate("document.querySelector('#archive-timeline').focus()").await.unwrap();
            let before = selection(&page).await.unwrap();
            press(&page, "ArrowRight", "ArrowRight", 39, 8).await;
            page.wait_for(&format!(
                "document.querySelector('#archive-timeline').dataset.selectionTo !== '{}'",
                before.1
            ))
            .await
            .unwrap();
            assert_eq!(export_state(&page).await, "loading", "kept through a key");
            let (x, y) = point_at(&page, A_START + 10 * 60_000).await;
            mouse(&page, "mouseMoved", x, y, 0).await;
            mouse(&page, "mousePressed", x, y, 1).await;
            mouse(&page, "mouseReleased", x, y, 0).await;
            assert_eq!(export_state(&page).await, "loading", "kept through a press");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A page left open reads the time again: after two hours a drag towards the end of the day reaches past the time the page was
/// opened (on a pointer press), and so does a key pressed on a timeline that was already focused (no focus event then).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_page_left_open_lets_a_selection_reach_the_new_now() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            // Focused before the clock moves, with the focus event delivered now (the tab has no OS focus under automation, so
            // the first key would otherwise deliver it): the key must read the time itself.
            page.send(
                "Emulation.setFocusEmulationEnabled",
                json!({ "enabled": true }),
            )
            .await
            .unwrap();
            page.evaluate("document.querySelector('#archive-timeline').focus()")
                .await
                .unwrap();
            f.advance(std::time::Duration::from_secs(7_200))
                .await
                .unwrap();
            let now = START_UNIX_MS + 7_200_000;
            press(&page, "End", "End", 35, 0).await;
            press(&page, "ArrowLeft", "ArrowLeft", 37, 8).await;
            let (_, to) = wait_selected(&page).await;
            assert!(
                to > START_UNIX_MS + 3_600_000 && to <= now,
                "the key reached {to}, the old now was {START_UNIX_MS}, the new one is {now}"
            );

            // A pointer press: it must read the time itself, too (the range is dropped first by Escape).
            press(&page, "Escape", "Escape", 27, 0).await;
            page.wait_for("!document.querySelector('#archive-timeline').dataset.selectionFrom")
                .await
                .unwrap();
            f.advance(std::time::Duration::from_secs(3_600))
                .await
                .unwrap();
            let now = START_UNIX_MS + 3 * 3_600_000;
            // The key above read 14:00; now it is 15:00, and a drag from 14:20 to 14:24 lies past the old reading.
            let (drag_from, drag_to) = (
                START_UNIX_MS + 2 * 3_600_000 + 20 * 60_000,
                START_UNIX_MS + 2 * 3_600_000 + 24 * 60_000,
            );
            drag(&page, drag_from, drag_to).await;
            let (from, to) = wait_selected(&page).await;
            assert!(
                from > START_UNIX_MS + 2 * 3_600_000 && to <= now && to - from > 2 * 60_000,
                "the drag gave {from}..{to}"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Past local midnight the calendar's today moves on: the old day loses `aria-current` and the new one gets it, when the
/// timeline gets focus (the day shown is not changed).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_page_left_open_past_midnight_moves_today_in_the_calendar() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            let current = |date: &'static str| {
                format!("document.querySelector(\".archive-day[data-date='{date}']\").getAttribute('aria-current')")
            };
            assert_eq!(page.evaluate(&current("2026-01-15")).await.unwrap(), "date");
            assert!(page.evaluate(&current("2026-01-16")).await.unwrap().is_null());
            // Twelve hours is midnight; a quarter of an hour more.
            f.advance(std::time::Duration::from_mins(735)).await.unwrap();
            // The tab has no OS focus under automation: have it act as focused, so that `focus()` fires the event.
            page.send("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).await.unwrap();
            // Nothing moved by itself.
            assert_eq!(page.evaluate(&current("2026-01-15")).await.unwrap(), "date");
            page.evaluate("document.querySelector('#archive-timeline').focus()").await.unwrap();
            page.wait_for(&format!("{} === 'date'", current("2026-01-16"))).await.unwrap();
            assert!(page.evaluate(&current("2026-01-15")).await.unwrap().is_null());
            assert_eq!(attr(&page, "#archive-page", "day").await, "2026-01-15", "the day shown stays");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
