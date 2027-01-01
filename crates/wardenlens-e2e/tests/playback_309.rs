//! Recorded playback in the full-screen view (task #309), through the real Leptos bundle in a real Chrome, the real
//! `wardenlens-api` recordings and clip routes over a fake world's recordings (the committed synthetic fixture, 2 s per
//! segment) and the fake live hub. Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a condition
//! on the page or on the hub.
//!
//! The recordings of `cam-sub`: run A is 30 segments (a minute) starting 30 minutes before the world's start, run B the
//! same starting 10 minutes before it; the timeline shows the last hour, so the two are two spans with a gap.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test of the page is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::live::{ClientClass, Stream};
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    ClipRequest, Fixture, LiveHub, Run, START_UNIX_MS, Session, Theme, World, dist, password,
};

const HUB_GUARD: Duration = Duration::from_secs(20);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// Run A: a minute of recording starting half an hour before the world's start.
const A_START: i64 = START_UNIX_MS - 1_800_000;
/// Run B: a minute of recording starting ten minutes before the world's start.
const B_START: i64 = START_UNIX_MS - 600_000;
const RUN_MS: i64 = 60_000;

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
}

async fn start() -> (Fixture, LiveHub) {
    start_with(world()).await
}

async fn start_with(world: World) -> (Fixture, LiveHub) {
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

/// Opens the full-screen view of `cam-sub` at `path` and waits for its timeline to have read the recordings.
async fn open_full(f: &Fixture, path: &str) {
    f.open(path).await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.wait_for("!!document.querySelector('#live-full')")
        .await
        .unwrap();
    f.wait_for("document.querySelector('#live-timeline')?.dataset.recordings === 'ready'")
        .await
        .unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
}

/// A condition that latches what the `<video>` did and is true once it has been at `readyState >= 2` and its
/// `currentTime` has advanced **by playing** (`live_305::plays`).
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

fn hide_page() -> &'static str {
    "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()"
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

/// What the page says about the bar.
async fn attr(page: &Session, selector: &str, name: &str) -> serde_json::Value {
    page.evaluate(&format!(
        "document.querySelector({selector:?})?.dataset[{name:?}] ?? null"
    ))
    .await
    .unwrap()
}

/// One pixel of the timeline in milliseconds, from the window and the element's width.
async fn ms_per_px(page: &Session) -> f64 {
    page.evaluate(
        "(() => { const t = document.querySelector('#live-timeline'); return (Number(t.dataset.windowEnd) - Number(t.dataset.windowStart)) / t.getBoundingClientRect().width; })()",
    )
    .await
    .unwrap()
    .as_f64()
    .unwrap()
}

fn clip_requests(f: &Fixture) -> Vec<ClipRequest> {
    f.world().clip_requests()
}

/// Criterion 2: clicking a recorded span plays from that time. The click on the middle of run A asks the clip route for a
/// minute from that time, the `<video>` plays it (its `currentTime` advances), the address says where it is, and the
/// live request is closed.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn clicking_a_recorded_span_plays_from_that_time() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, "/live/cam-sub").await;
            let page = f.page();
            // Live first: the main stream plays and the timeline shows the two runs.
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(attr(&page, "#live-full", "view").await, "live");
            assert_eq!(attr(&page, "#live-timeline", "spans").await, "2");
            assert!(clip_requests(f).is_empty(), "no clip is asked for while live");
            let px = ms_per_px(&page).await;

            click(&page, f.browser().layers(), ".timeline-span").await;
            page.wait_for("location.search.startsWith('?t=')").await.unwrap();
            // The live request closes; the clip plays.
            hub.wait_until("the live stream is closed for the recording", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            page.wait_for("document.querySelector('#live-full').dataset.view === 'recorded'").await.unwrap();
            // The live stream's latch is spent: the clip has to play on its own account.
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(attr(&page, "#live-playback", "clipState").await, "none");
            assert_eq!(
                page.evaluate("(() => { const v = document.querySelector('#live-full-video'); return [v.videoWidth, v.videoHeight, v.src.startsWith('blob:')]; })()")
                    .await
                    .unwrap(),
                json!([320, 180, true])
            );

            // The request: one clip, for the camera, from about the middle of run A, a minute long.
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 1, "{asked:?}");
            let want = A_START + RUN_MS / 2;
            assert_eq!(asked[0].camera, "cam-sub");
            assert!(!asked[0].download);
            let off = f64::from(i32::try_from(asked[0].from_ms - want).unwrap());
            assert!(off.abs() <= 1.5 * px, "from {} is {off} ms from the click ({px} ms per pixel)", asked[0].from_ms);
            assert_eq!(asked[0].to_ms - asked[0].from_ms, 60_000);
            // The address carries the time asked for, and the clip starts at the fragment that holds it (a fragment is 1 s).
            let t = page.evaluate("Number(new URLSearchParams(location.search).get('t'))").await.unwrap().as_i64().unwrap();
            assert_eq!(t, asked[0].from_ms);
            let clip_start = attr(&page, "#live-playback", "clipStart").await.as_str().unwrap().parse::<i64>().unwrap();
            assert!(clip_start <= t && t - clip_start < 1000, "clip start {clip_start}, asked {t}");
            // The playhead is on the timeline and is inside run A.
            let head = attr(&page, "#live-playback", "playhead").await.as_str().unwrap().parse::<i64>().unwrap();
            assert!(head >= clip_start && head <= A_START + RUN_MS, "{head}");
            assert_eq!(page.evaluate("document.querySelectorAll('.timeline-playhead').length").await.unwrap(), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A click at the drawn left edge of a span (one CSS pixel inside its rectangle) plays that span from its start, not the
/// span before it or nothing: the click is mapped through the drawing's own box, not the bordered timeline around it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_click_at_the_drawn_left_edge_of_a_span_plays_that_span() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, "/live/cam-sub").await;
            let page = f.page();
            assert_eq!(attr(&page, "#live-timeline", "spans").await, "2");
            let px = ms_per_px(&page).await;
            let at = page
                .evaluate("(() => { const r = document.querySelectorAll('.timeline-span')[1].getBoundingClientRect(); return [r.left + 1, r.top + r.height / 2]; })()")
                .await
                .unwrap();
            let (x, y) = (at[0].as_f64().unwrap(), at[1].as_f64().unwrap());
            for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
                page.send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
                )
                .await
                .unwrap();
            }
            page.wait_for("location.search.startsWith('?t=')").await.unwrap();
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'none' && !!document.querySelector('#live-playback').dataset.clipStart").await.unwrap();
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 1, "{asked:?}");
            // Run B, from its start or within a few pixels of it (the rectangle's edge is a rounded drawing unit).
            let off = f64::from(i32::try_from(asked[0].from_ms - B_START).unwrap());
            assert!(off >= 0.0 && off <= 4.0 * px, "from {} is {off} ms after run B's start ({px} ms per px)", asked[0].from_ms);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 3: the download asks the clip route for the same range with `download=1`; "Go live" goes back to the live
/// stream.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn download_asks_for_download_1_and_go_live_returns_to_the_live_stream() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, "/live/cam-sub").await;
            let page = f.page();
            // Live: nothing to download, nothing to go back to.
            assert_eq!(page.evaluate("document.querySelector('#live-download').disabled").await.unwrap(), true);
            assert_eq!(page.evaluate("document.querySelector('#live-go-live').disabled").await.unwrap(), true);
            click(&page, f.browser().layers(), ".timeline-span:nth-of-type(2)").await;
            page.wait_for("document.querySelector('#live-full').dataset.view === 'recorded'").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(page.evaluate("document.querySelector('#live-download').disabled").await.unwrap(), false);

            // The browser must not write the file anywhere: the download is refused after the request was made.
            page.send("Page.setDownloadBehavior", json!({ "behavior": "deny" })).await.unwrap();
            click(&page, f.browser().layers(), "#live-download").await;
            page.wait_for("document.querySelector('#live-playback').dataset.saved === '1'").await.unwrap();
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 2, "{asked:?}");
            assert!(!asked[0].download && asked[1].download, "{asked:?}");
            assert_eq!((asked[1].from_ms, asked[1].to_ms), (asked[0].from_ms, asked[0].to_ms), "the same range");
            assert!((B_START..=B_START + RUN_MS).contains(&asked[1].from_ms), "{asked:?}");
            // A download does not disturb what plays.
            assert_eq!(attr(&page, "#live-full", "view").await, "recorded");

            // Go live: the address loses its time, the main stream opens and plays, and no further clip is asked for.
            click(&page, f.browser().layers(), "#live-go-live").await;
            page.wait_for("location.search === '' && document.querySelector('#live-full').dataset.view === 'live'").await.unwrap();
            hub.wait_until("the main stream is open again", HUB_GUARD, |s| s.open_of("cam-sub", Stream::Main) == 1)
                .await
                .unwrap();
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live/cam-sub");
            assert_eq!(page.evaluate("document.querySelector('#live-full-video').src.startsWith('blob:')").await.unwrap(), true);
            assert_eq!(page.evaluate("document.querySelector('#live-go-live').disabled").await.unwrap(), true);
            assert_eq!(clip_requests(f).len(), 2, "going live asks for no clip");
            // Going live reads the recordings again, so what was recorded while the user watched is on the timeline.
            page.wait_for("document.querySelector('#live-timeline').dataset.recordings === 'ready'").await.unwrap();
            let listings = f.world().requests().into_iter().filter(|r| r.starts_with("/api/v1/recordings?")).count();
            assert_eq!(listings, 2, "one listing at the start and one when going live");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A link with a time plays from it after a reload (the address is the state), and a time that is not one is the live view
/// and asks for no clip. A time in a gap with nothing recorded after it for a minute says so.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_address_carries_the_time_and_a_bad_time_is_live() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            let page = f.page();
            let t = A_START + 20_000;
            open_full(f, &format!("/live/cam-sub?t={t}")).await;
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 1, "{asked:?}");
            assert_eq!(asked[0].from_ms, t);
            // Opening the same address again (a reload, a shared link) plays from the same place.
            open_full(f, &format!("/live/cam-sub?t={t}")).await;
            page.wait_for("document.querySelector('#live-full').dataset.view === 'recorded'")
                .await
                .unwrap();
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(clip_requests(f).len(), 2);
            assert_eq!(clip_requests(f)[1].from_ms, t);

            // Nothing recorded for the minute after a time in the long gap: the notice says so, and nothing plays.
            let gap = A_START + 600_000;
            open_full(f, &format!("/live/cam-sub?t={gap}")).await;
            page.wait_for(
                "document.querySelector('#live-playback').dataset.clipState === 'no-recording'",
            )
            .await
            .unwrap();
            assert_eq!(
                page.evaluate("document.querySelector('#live-playback-notice').hidden")
                    .await
                    .unwrap(),
                false
            );
            assert_eq!(
                page.evaluate("document.querySelector('#live-playback-notice').textContent")
                    .await
                    .unwrap(),
                "No recording at that time."
            );
            assert_eq!(clip_requests(f).last().map(|r| r.from_ms), Some(gap));

            // Times that are not times: the live view, and no clip request for any of them.
            let before = clip_requests(f).len();
            for bad in [
                "t=abc",
                "t=0",
                "t=-5",
                "t=99999999999999",
                "t=",
                "t=1&t=2",
                "x=1",
            ] {
                open_full(f, &format!("/live/cam-sub?{bad}")).await;
                assert_eq!(attr(&page, "#live-full", "view").await, "live", "{bad}");
            }
            assert_eq!(
                clip_requests(f).len(),
                before,
                "a bad time asks for no clip"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Previous and next recording step by segment from the playhead; the speed button cycles and sets the rate of the
/// playing clip; the arrow keys move the playhead. The page is hidden, so no clip is loaded and the playhead is exactly
/// where the address says.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn previous_next_speed_and_the_keyboard() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            let page = f.page();
            // Previous and next, with the page hidden so the playhead stays where the address puts it.
            let at = A_START + 31_500;
            open_full(f, &format!("/live/cam-sub?t={at}")).await;
            // A touch drag down on the timeline is not the swipe that closes the view: only the video area is (the bar
            // stops the pointer events). The deep link closes by replacing the address, which is done by the time the
            // next command is answered.
            page.evaluate(
                "(() => { const e = document.querySelector('#live-timeline'); const fire = (t, y) => e.dispatchEvent(new PointerEvent(t, { pointerType: 'touch', clientX: 100, clientY: y, bubbles: true })); fire('pointerdown', 100); fire('pointerup', 400); return true; })()",
            )
            .await
            .unwrap();
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live/cam-sub");
            assert_eq!(page.evaluate("!!document.querySelector('#live-full')").await.unwrap(), true);
            page.evaluate(hide_page()).await.unwrap();
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'none' && !document.querySelector('#live-full-video').getAttribute('src')").await.unwrap();
            assert_eq!(attr(&page, "#live-playback", "playhead").await, json!(at.to_string()));
            click(&page, f.browser().layers(), "#live-previous").await;
            page.wait_for(&format!("location.search === '?t={}'", A_START + 30_000)).await.unwrap();
            // At 30 s into the run the playhead is on a segment start: previous is the one before it, next the one after.
            click(&page, f.browser().layers(), "#live-next").await;
            page.wait_for(&format!("location.search === '?t={}'", A_START + 32_000)).await.unwrap();
            click(&page, f.browser().layers(), "#live-previous").await;
            page.wait_for(&format!("location.search === '?t={}'", A_START + 30_000)).await.unwrap();
            // The first segment of the window has no previous; the last has no next.
            open_full(f, &format!("/live/cam-sub?t={A_START}")).await;
            page.evaluate(hide_page()).await.unwrap();
            page.wait_for("document.querySelector('#live-previous').disabled").await.unwrap();
            assert_eq!(page.evaluate("document.querySelector('#live-next').disabled").await.unwrap(), false);
            open_full(f, &format!("/live/cam-sub?t={}", B_START + RUN_MS - 1_500)).await;
            page.evaluate(hide_page()).await.unwrap();
            page.wait_for("document.querySelector('#live-next').disabled").await.unwrap();
            // The arrow keys: a step of ten seconds, inside the run.
            open_full(f, &format!("/live/cam-sub?t={}", B_START + 10_000)).await;
            page.evaluate(hide_page()).await.unwrap();
            page.evaluate("document.querySelector('#live-timeline').focus()").await.unwrap();
            press(&page, "ArrowRight", "ArrowRight", 39).await;
            page.wait_for(&format!("location.search === '?t={}'", B_START + 20_000)).await.unwrap();
            press(&page, "ArrowLeft", "ArrowLeft", 37).await;
            page.wait_for(&format!("location.search === '?t={}'", B_START + 10_000)).await.unwrap();

            // In a gap: a step back does not jump forward over the playhead to the next recording (nothing happens), and a
            // step forward plays what follows, as a click in the gap does.
            let gap = A_START + 600_000;
            open_full(f, &format!("/live/cam-sub?t={gap}")).await;
            page.evaluate(hide_page()).await.unwrap();
            page.evaluate("document.querySelector('#live-timeline').focus()").await.unwrap();
            press(&page, "ArrowLeft", "ArrowLeft", 37).await;
            assert_eq!(page.evaluate("location.search").await.unwrap(), format!("?t={gap}"));
            press(&page, "ArrowRight", "ArrowRight", 39).await;
            page.wait_for(&format!("location.search === '?t={B_START}'")).await.unwrap();

            // Speed: only while a recording plays; it persists to the next clip and resets when going live.
            open_full(f, &format!("/live/cam-sub?t={}", A_START + 5_000)).await;
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            for (label, rate) in [("1.5x", 1.5), ("2x", 2.0), ("4x", 4.0), ("0.5x", 0.5), ("1x", 1.0)] {
                click(&page, f.browser().layers(), "#live-speed").await;
                page.wait_for(&format!("document.querySelector('#live-speed').textContent === {label:?}")).await.unwrap();
                assert_eq!(
                    page.evaluate("document.querySelector('#live-full-video').playbackRate").await.unwrap().as_f64(),
                    Some(rate),
                    "{label}"
                );
            }
            // Going live leaves the speed button disabled and the live stream at real time, whatever the speed was.
            click(&page, f.browser().layers(), "#live-speed").await;
            page.wait_for("document.querySelector('#live-speed').textContent === '1.5x'").await.unwrap();
            click(&page, f.browser().layers(), "#live-go-live").await;
            page.wait_for("document.querySelector('#live-full').dataset.view === 'live'").await.unwrap();
            assert_eq!(page.evaluate("document.querySelector('#live-speed').disabled").await.unwrap(), true);
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(page.evaluate("document.querySelector('#live-full-video').playbackRate").await.unwrap().as_f64(), Some(1.0));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Esc, the back button and the close button still leave the full-screen view in one step from recorded playback (every
/// change of the playback address replaces the entry), and the clip is released.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn closing_from_recorded_playback_returns_to_the_grid_in_one_step() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            f.set_view(1280, Theme::Light).await.unwrap();
            let page = f.page();
            page.wait_for("!!document.querySelector('.live-tile')").await.unwrap();
            for how in ["escape", "back", "close button"] {
                click(&page, f.browser().layers(), ".live-tile[data-camera-id=\"cam-sub\"] .tile-open").await;
                page.wait_for("!!document.querySelector('#live-full') && document.querySelector('#live-timeline')?.dataset.recordings === 'ready'").await.unwrap();
                click(&page, f.browser().layers(), ".timeline-span").await;
                page.wait_for("document.querySelector('#live-full').dataset.view === 'recorded'").await.unwrap();
                click(&page, f.browser().layers(), ".timeline-span:nth-of-type(2)").await;
                page.evaluate("window.__plays = {}").await.unwrap();
                page.wait_for(&format!("Number(document.querySelector('#live-playback').dataset.clipStart) >= {}", B_START - 1_000)).await.unwrap();
                page.wait_for(&plays("#live-full-video")).await.unwrap();
                match how {
                    "escape" => press(&page, "Escape", "Escape", 27).await,
                    "back" => {
                        page.evaluate("history.back()").await.unwrap();
                    }
                    _ => {
                        click(&page, f.browser().layers(), "#live-full-close").await;
                    }
                }
                page.wait_for("!document.querySelector('#live-full')").await.unwrap();
                assert_eq!(page.evaluate("location.pathname + location.search").await.unwrap(), "/live", "{how}");
                // The tiles are back on their sub stream and the full-screen view holds no stream.
                hub.wait_until(how, HUB_GUARD, |s| {
                    s.open_of("cam-sub", Stream::Main) == 0 && s.open_of("cam-sub", Stream::Sub) == 1
                })
                .await
                .unwrap();
            }
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The playback view at 360, 768, 1280, 1920 and 2560 px, light and dark, each compared with its committed baseline
/// (`playback.<width>.<theme>`, ADR 0011 sections 6 and 7). The page is hidden after the load, which releases the clip and
/// the live stream and leaves the `<video>` empty, so the picture is the same on every run (a frame of video is not): the
/// timeline with its two spans, the playhead at the address's time, the clock and the controls.
/// `WARDENLENS_BLESS=1` writes a baseline whose comparison failed (refused in CI).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_playback_view_shots_at_every_width_and_theme() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, &format!("/live/cam-sub?t={}", A_START + 30_000)).await;
            let page = f.page();
            page.evaluate(hide_page()).await.unwrap();
            hub.wait_until("no stream while shooting", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'none' && !document.querySelector('#live-full-video').getAttribute('src')").await.unwrap();
            let baselines = f.baselines().unwrap();
            f.matrix("playback", &baselines, async |f, width, _theme| {
                // The bar is under the video, inside the window, as wide as the window less its padding; the timeline and
                // the five controls are there, and the playhead is on a span (read from the DOM, so a baseline blessed with
                // the wrong layout cannot pass quietly).
                let layout = f
                    .page()
                    .evaluate(&format!(
                        "(() => {{ const r = (s) => document.querySelector(s).getBoundingClientRect(); const bar = r('#live-playback'); const tl = r('#live-timeline'); const head = r('.timeline-playhead'); const spans = [...document.querySelectorAll('.timeline-span')].map((e) => e.getBoundingClientRect()); const inside = (a, b) => a.left >= b.left - 0.5 && a.right <= b.right + 0.5; return {{ bar: bar.bottom <= innerHeight + 0.5 && bar.width === innerWidth && innerWidth === {width}, timeline: tl.width > 200 && tl.height >= 40 && inside(tl, bar), head: head.width > 0 && spans.some((s) => head.left >= s.left - 0.5 && head.right <= s.right + 0.5), buttons: [...document.querySelectorAll('.live-full-controls button')].every((b) => {{ const q = b.getBoundingClientRect(); return q.width >= 44 && q.height >= 44 && q.right <= innerWidth && q.bottom <= innerHeight; }}) }}; }})()"
                    ))
                    .await?;
                assert_eq!(
                    layout,
                    json!({ "bar": true, "timeline": true, "head": true, "buttons": true }),
                    "the playback view at {width} px"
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

/// A clip that plays to its end goes on to the next recording (across the gap), and the last recording's end goes live.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_clip_that_ends_goes_on_to_the_next_recording_and_the_last_one_goes_live() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            let page = f.page();
            // The last four seconds of run A: when they have played the next recording, run B, starts.
            open_full(f, &format!("/live/cam-sub?t={}", A_START + RUN_MS - 4_000)).await;
            page.wait_for(&format!("location.search === '?t={B_START}'")).await.unwrap();
            page.wait_for(&format!("Number(document.querySelector('#live-playback').dataset.clipStart) === {B_START}")).await.unwrap();
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            let asked = clip_requests(f);
            assert_eq!(asked.len(), 2, "{asked:?}");
            assert_eq!(asked[1].from_ms, B_START);

            // The last four seconds of the last recording: nothing recorded follows, so the view goes live.
            open_full(f, &format!("/live/cam-sub?t={}", B_START + RUN_MS - 4_000)).await;
            page.wait_for("location.search === '' && document.querySelector('#live-full').dataset.view === 'live'").await.unwrap();
            hub.wait_until("the live stream is open", HUB_GUARD, |s| s.open_of("cam-sub", Stream::Main) == 1)
                .await
                .unwrap();
            assert_eq!(clip_requests(f).len(), 3, "going live asks for no clip");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// More recordings than one page of the listing: the timeline reads the next page by its cursor and shows all of it as one
/// span (1100 segments of two seconds are 2200 s of the hour).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_listing_is_read_page_by_page() {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-sub", "Front door")
            .unwrap()
            .with_recordings(
                "cam-sub",
                &[Run {
                    ago_ms: 2_400_000,
                    segments: 1100,
                }],
            )
            .unwrap();
        let (f, _hub) = start_with(world).await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, "/live/cam-sub").await;
            let page = f.page();
            assert_eq!(attr(&page, "#live-timeline", "spans").await, "1");
            let listing: Vec<String> = f
                .world()
                .requests()
                .into_iter()
                .filter(|r| r.starts_with("/api/v1/recordings?"))
                .collect();
            assert_eq!(listing.len(), 2, "{listing:?}");
            assert!(!listing[0].contains("cursor="), "{listing:?}");
            assert!(listing[1].contains("cursor="), "{listing:?}");
            // The span is 2200 s of the 3600 s window: the second page is in it.
            let ratio = page
                .evaluate("document.querySelector('.timeline-span').getBoundingClientRect().width / document.querySelector('#live-timeline').getBoundingClientRect().width")
                .await
                .unwrap()
                .as_f64()
                .unwrap();
            assert!((ratio - 2200.0 / 3600.0).abs() < 0.01, "{ratio}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A second click on the same spot after a refused clip plays it (#581's retry, #309 round 4): the address already holds
/// that time, so the router has nothing to change; the click must still start a request. The page's own `fetch` answers
/// the first clip request with a `503` (and a `Retry-After` too long to wait for, so the page shows "busy" at once), then
/// goes to the real route.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_second_click_on_the_same_spot_after_a_refused_clip_plays() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, "/live/cam-sub").await;
            let page = f.page();
            page.evaluate(
                r"(() => {
  const real = window.fetch.bind(window);
  let refused = 0;
  window.__refused = () => refused;
  window.fetch = (input, init) => {
    const url = typeof input === 'string' ? input : input.url;
    if (url.includes('/clip?') && refused === 0) {
      refused += 1;
      return Promise.resolve(new Response(null, { status: 503, headers: { 'Retry-After': '3600' } }));
    }
    return real(input, init);
  };
  return true;
})()",
            )
            .await
            .unwrap();

            click(&page, f.browser().layers(), ".timeline-span").await;
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'busy'")
                .await
                .unwrap();
            assert_eq!(page.evaluate("window.__refused()").await.unwrap(), json!(1));
            let t = page.evaluate("location.search").await.unwrap();

            // The same spot again: the address does not change, the clip is asked for and plays.
            click(&page, f.browser().layers(), ".timeline-span").await;
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'none' && !!document.querySelector('#live-playback').dataset.clipStart")
                .await
                .unwrap();
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(page.evaluate("location.search").await.unwrap(), t);
            assert_eq!(clip_requests(f).len(), 1, "only the retry reached the route");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Where each picture differs from the one before it. The pictures are kept, because this happens too rarely to look for it
/// again (#908).
fn what_differs(dir: &std::path::Path, pictures: &[Vec<u8>]) -> String {
    std::fs::create_dir_all(dir).unwrap();
    for (n, picture) in pictures.iter().enumerate() {
        std::fs::write(dir.join(format!("paused-clip-{n}.png")), picture).unwrap();
    }
    let image = |picture: &[u8]| wardenlens_e2e::png::decode(picture).unwrap();
    let steps = pictures.iter().zip(pictures.iter().skip(1)).map(|(a, b)| {
        let verdict = wardenlens_e2e::compare::compare(&image(a), &image(b));
        format!("equal: {}, {verdict:?}", a == b)
    });
    let steps: Vec<_> = steps.collect();
    format!(
        "{}; the pictures are in {}",
        steps.join("; "),
        dir.display()
    )
}

#[test]
fn a_failed_comparison_says_where_the_pictures_differ() {
    use wardenlens_e2e::png::{Image, encode};
    let picture = |last: u8| {
        let mut rgba = vec![255; 3 * 2 * 4];
        rgba[4 * 4] = last;
        encode(&Image::new(3, 2, rgba).unwrap())
    };
    let dir = tempfile::tempdir().unwrap();
    let text = what_differs(dir.path(), &[picture(0), picture(0), picture(9)]);
    assert_eq!(
        std::fs::read(dir.path().join("paused-clip-2.png")).unwrap(),
        picture(9)
    );
    assert!(
        text.starts_with("equal: true, Match; equal: false, Mismatch("),
        "{text}"
    );
    assert!(text.contains("count: 1, bounds: (1, 1, 1, 1)"), "{text}");
}

/// ADR 0011 section 5 item 7, the measurement #285 owed (M14 seeked a `data:` URL, not the production path): a clip that
/// plays through the real `fetch` into `MediaSource` and a `blob:` URL is paused and seeked to the fixed time (0.5 s,
/// frame 5 of the 10 fps fixture). The `seeked` listener and the frame callback are registered **before** the seek (M13);
/// the page then shoots three times and the three pictures are byte-identical, where a playing video gives a different
/// frame every time (M14). `Fixture::shoot` itself also compares two captures and the page's twelve frames.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_clip_paused_and_seeked_through_media_source_shoots_identically() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, &format!("/live/cam-sub?t={}", A_START + 30_000)).await;
            let page = f.page();
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            // The production path: a blob: URL (MediaSource), at the fixture's size.
            assert_eq!(
                page.evaluate("(() => { const v = document.querySelector('#live-full-video'); return [v.videoWidth, v.videoHeight, v.src.startsWith('blob:')]; })()")
                    .await
                    .unwrap(),
                json!([320, 180, true])
            );
            let seek = page
                .evaluate_awaited(
                    "(async () => { const v = document.querySelector('#live-full-video'); v.pause(); const seeked = new Promise((r) => v.addEventListener('seeked', r, { once: true })); const frame = new Promise((r) => v.requestVideoFrameCallback((_now, meta) => r(meta.mediaTime))); v.currentTime = 0.5; await seeked; const mediaTime = await frame; return { time: v.currentTime, paused: v.paused, seeking: v.seeking, ready: v.readyState, mediaTime }; })()",
                )
                .await
                .unwrap();
            assert_eq!(seek["paused"], true, "{seek}");
            assert_eq!(seek["seeking"], false, "{seek}");
            assert!(seek["ready"].as_i64().unwrap() >= 2, "{seek}");
            assert!((seek["time"].as_f64().unwrap() - 0.5).abs() < 0.001, "{seek}");
            // The frame that was presented is the one at the seek target (the fixture runs at 10 fps: one frame is 0.1 s).
            assert!((seek["mediaTime"].as_f64().unwrap() - 0.5).abs() <= 0.1, "{seek}");
            let first = f.shoot().await.unwrap();
            let second = f.shoot().await.unwrap();
            let third = f.shoot().await.unwrap();
            assert!(
                first == second && second == third,
                "three shots of a paused, seeked clip differ ({seek}): {}",
                what_differs(&wardenlens_e2e::paths::diff_dir(&std::env::vars().collect()), &[first, second, third])
            );
            // Still where it was put: nothing in the page resumed it.
            assert_eq!(
                page.evaluate("(() => { const v = document.querySelector('#live-full-video'); return [v.paused, v.currentTime]; })()")
                    .await
                    .unwrap(),
                json!([true, seek["time"]])
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// ADR 0011 section 5 item 7, the live-tile mask (M20 measured a `<video>` inside a fixed tile; this is the container, on
/// the production `MediaSource` path): the inspector sheet hides what carries `data-wl-live`, with its box unchanged, while
/// the video keeps playing under the mask. Three shots of the playing, masked page are byte-identical and the video's
/// `currentTime` has advanced in between, so the shots are stable because of the mask and not because the video stopped.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_playing_clip_under_the_live_mask_shoots_identically_while_it_keeps_playing() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, &format!("/live/cam-sub?t={}", A_START + 30_000)).await;
            let page = f.page();
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            // The box that holds the video carries `data-wl-live` itself since #637, but the recorded view's bar shows a clock
            // that moves with the picture, so this test masks the whole view as it always did (`#live-full`, one level up).
            page.evaluate("(() => { document.querySelector('#live-full').setAttribute('data-wl-live', ''); return true; })()")
                .await
                .unwrap();
            let state = page
                .evaluate("(() => { const c = document.querySelector('#live-full'); const r = c.getBoundingClientRect(); const v = document.querySelector('#live-full-video'); const cs = getComputedStyle(c); return { containerVisible: cs.visibility === 'visible', background: cs.backgroundColor, videoHidden: getComputedStyle(v).visibility === 'hidden', box: r.width > 0 && r.height > 0 }; })()")
                .await
                .unwrap();
            assert_eq!(state, json!({ "containerVisible": true, "background": "rgb(0, 0, 0)", "videoHidden": true, "box": true }));
            let before = page.evaluate("document.querySelector('#live-full-video').currentTime").await.unwrap().as_f64().unwrap();
            let first = f.shoot().await.unwrap();
            let second = f.shoot().await.unwrap();
            let third = f.shoot().await.unwrap();
            assert!(first == second && second == third, "three shots under the mask differ");
            page.wait_for(&format!("document.querySelector('#live-full-video').currentTime > {before} + 0.2 && !document.querySelector('#live-full-video').paused"))
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A `401` that answers a clip request which a scrub has superseded meanwhile still ends the session (#640, #649): the
/// request was made under the session, and the answer says it is gone. The browser's `fetch` is held so that the reply
/// of the first request arrives only after the second click has superseded it, without a sleep: the test waits for the
/// held request, scrubs, and releases only the first reply (the second stays held, so it cannot be what ends the
/// session).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_401_on_a_clip_request_superseded_in_flight_ends_the_session() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, "/live/cam-sub").await;
            let page = f.page();
            f.world().answer_401_on("/api/v1/cameras/cam-sub/clip");
            // Hold the reply of every clip fetch until the test lets it through.
            page.evaluate(
                "(() => { const real = window.fetch.bind(window); window.__held = []; window.fetch = (input, init) => { const p = real(input, init); const url = typeof input === 'string' ? input : input.url; if (!url.includes('/clip')) return p; return p.then((r) => new Promise((resolve) => { window.__held.push(() => resolve(r)); })); }; return true; })()",
            )
            .await
            .unwrap();
            click(&page, f.browser().layers(), ".timeline-span:nth-of-type(2)").await;
            // The first request is out and its reply is held: it is in flight.
            page.wait_for("window.__held.length === 1").await.unwrap();
            assert_eq!(clip_requests(f).len(), 1, "one clip asked");
            // The scrub: a click on the other span plays from there, so the first request is superseded.
            click(&page, f.browser().layers(), ".timeline-span:nth-of-type(1)").await;
            page.wait_for("window.__held.length === 2").await.unwrap();
            assert_eq!(
                page.evaluate("document.querySelector('#live-full').dataset.view").await.unwrap(),
                "recorded"
            );
            // Still signed in: nothing has answered yet.
            assert_eq!(f.world().session_count(), 1);
            // Only the superseded request's reply is let through.
            page.evaluate("(() => { window.__held[0](); return true; })()").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            let at = page.evaluate("location.pathname + location.search").await.unwrap();
            let at = at.as_str().unwrap();
            assert!(at.starts_with("/login?next=%2Flive%2Fcam-sub"), "{at}");
            assert_eq!(
                page.evaluate("window.__held.length").await.unwrap(),
                2,
                "the second reply was never released"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A late `401` of an old sign-in does not end a newer one (#653, the identity wiring of `fetch_media`): the clip request is
/// made under the first session and its reply (a `401`) is held; the user signs out and in again (a new session, so a new
/// CSRF token); the held reply is then released. The request carried the first session's token, so the new session stays.
/// The held `fetch` and the event-loop flush below wait on conditions, not on time.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_late_401_of_an_old_sign_in_leaves_the_new_session_active() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f, "/live/cam-sub").await;
            let page = f.page();
            f.world().answer_401_on("/api/v1/cameras/cam-sub/clip");
            page.evaluate(
                "(() => { const real = window.fetch.bind(window); window.__held = []; window.fetch = (input, init) => { const p = real(input, init); const url = typeof input === 'string' ? input : input.url; if (!url.includes('/clip')) return p; return p.then((r) => new Promise((resolve) => { window.__held.push(() => resolve(r)); })); }; return true; })()",
            )
            .await
            .unwrap();
            click(&page, f.browser().layers(), ".timeline-span:nth-of-type(2)").await;
            // The request is out and its reply (a 401) is held.
            page.wait_for("window.__held.length === 1").await.unwrap();
            assert_eq!(f.world().session_count(), 1);

            // Sign out, then in again through the form: a new session with a new token.
            // The button is pressed by script (as adversary_534_r1 does), not by a pointer click.
            page.evaluate("document.getElementById('logout-button').click()").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(f.world().session_count(), 0, "the logout ended the session");
            for (id, value) in [("login-username", "viewer-1"), ("login-password", password())] {
                page.evaluate(&format!(
                    "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return e.value; }})()"
                ))
                .await
                .unwrap();
            }
            click(&page, f.browser().layers(), "#login-submit").await;
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            assert_eq!(f.world().session_count(), 1, "the second sign-in");

            // The old request's reply is let through. Then the page's event loop is flushed (message-channel hops, no timers),
            // so that whatever the reply did has been done.
            page.evaluate("(() => { window.__held[0](); return true; })()").await.unwrap();
            page.evaluate_awaited(
                "(async () => { for (let i = 0; i < 8; i++) { await new Promise((r) => { const c = new MessageChannel(); c.port1.onmessage = () => r(); c.port2.postMessage(0); }); } return true; })()",
            )
            .await
            .unwrap();
            assert_eq!(
                page.evaluate("document.documentElement.getAttribute('data-wl-ready')").await.unwrap(),
                "live",
                "a late 401 of the first sign-in ended the new session"
            );
            let at = page.evaluate("location.pathname").await.unwrap();
            assert_eq!(at, "/live/cam-sub");
            assert_eq!(f.world().session_count(), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
