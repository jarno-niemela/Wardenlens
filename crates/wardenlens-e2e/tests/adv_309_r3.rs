//! Adversary round 3 for #309: a control whose target is the time the address already holds. Every control goes
//! through `go(Some(ms))` -> `navigate(replace)` -> the `at` memo -> the load effect, and a memo that does not change
//! does not run the effect: a "Prev" or `ArrowLeft` whose target equals the current `?t` does nothing at all, although
//! the playhead is elsewhere. With the clip paused at a known position (no clock decides anything), the control is
//! pressed, one macrotask is let through (the click's handlers and their microtasks have run by then), and the page is
//! asked whether anything was (re)loaded. Loopback only, an ephemeral port, no sleeps.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Run, START_UNIX_MS, Session, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
/// Run A: 30 segments of 2 s, half an hour before the world's start.
const A_START: i64 = START_UNIX_MS - 1_800_000;
/// Run B: the same, ten minutes before it (a separate span).
const B_START: i64 = START_UNIX_MS - 600_000;

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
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

/// Opens `/live/cam-sub?t=<at>`, waits for the clip to be attached and its metadata loaded, pauses it and puts it
/// `into_s` seconds into the clip; waits until the bar's playhead says the wall time that position is. Returns the
/// clip's object URL.
async fn paused_at(f: &Fixture, at: i64, into_s: f64, playhead: i64) -> String {
    f.open(&format!("/live/cam-sub?t={at}")).await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.wait_for("document.querySelector('#live-timeline')?.dataset.recordings === 'ready'")
        .await
        .unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    let page = f.page();
    page.wait_for(
        "(() => { const v = document.querySelector('#live-full-video'); const b = document.querySelector('#live-playback'); return !!v && !!b && b.dataset.clipState === 'none' && !!b.dataset.clipStart && v.src.startsWith('blob:') && v.readyState >= 1; })()",
    )
    .await
    .unwrap();
    assert_eq!(
        page.evaluate("Number(document.querySelector('#live-playback').dataset.clipStart)")
            .await
            .unwrap(),
        json!(at),
        "precondition: the clip starts at the time asked for (a segment start)"
    );
    page.evaluate(&format!(
        "(() => {{ const v = document.querySelector('#live-full-video'); v.pause(); v.currentTime = {into_s}; return true; }})()"
    ))
    .await
    .unwrap();
    page.wait_for(&format!(
        "document.querySelector('#live-full-video').paused && !document.querySelector('#live-full-video').seeking && Number(document.querySelector('#live-playback').dataset.playhead) === {playhead}"
    ))
    .await
    .unwrap();
    page.evaluate("document.querySelector('#live-full-video').src")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// After a control: lets one macrotask through (the input event's handlers, the router and the effects they queue are
/// microtasks of the event, all run by then) and reports `[location.search, video.src, clipState]`.
async fn after_one_task(page: &Session) -> serde_json::Value {
    page.evaluate_awaited(
        "new Promise((r) => setTimeout(r, 0)).then(() => [location.search, document.querySelector('#live-full-video').getAttribute('src') ?? '', document.querySelector('#live-playback').dataset.clipState])",
    )
    .await
    .unwrap()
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

/// "Prev" 1.5 s into a segment that was started from its start (as "Next" and "Prev" themselves start it) targets that
/// segment's start (`previous_start`: the latest start more than a second back), which is exactly the `?t` already in
/// the address. The button is enabled and pressed, and nothing happens: no new clip, no new address, the playhead
/// stays. So after any "Prev" or "Next" press, a later "Prev" (more than a second in) is dead for the whole segment.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn previous_a_second_into_a_segment_started_from_its_start_does_something() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let at = A_START + 30_000;
            let src = paused_at(f, at, 1.5, at + 1_500).await;
            let page = f.page();
            assert_eq!(
                page.evaluate("document.querySelector('#live-previous').disabled").await.unwrap(),
                json!(false),
                "precondition: Prev is enabled"
            );
            let before = f.world().clip_requests().len();
            click(&page, f.browser().layers(), "#live-previous").await;
            let got = after_one_task(&page).await;
            let unchanged = json!([format!("?t={at}"), src, "none"]);
            assert_ne!(
                got, unchanged,
                "Prev at playhead {} (address ?t={at}) did nothing: same address, same clip, no request (clip requests {before} -> {})",
                at + 1_500,
                f.world().clip_requests().len()
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// `ArrowLeft` 5 s into a span that was started from its start: the step back lands in the gap before the span, so the
/// target is the span's start (`step_target`), which is the `?t` already in the address. Nothing happens.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn arrow_left_five_seconds_into_a_span_started_from_its_start_does_something() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let at = B_START;
            let src = paused_at(f, at, 5.0, at + 5_000).await;
            let page = f.page();
            page.evaluate("document.querySelector('#live-timeline').focus()")
                .await
                .unwrap();
            press(&page, "ArrowLeft", "ArrowLeft", 37).await;
            let got = after_one_task(&page).await;
            let unchanged = json!([format!("?t={at}"), src, "none"]);
            assert_ne!(
                got,
                unchanged,
                "ArrowLeft at playhead {} (address ?t={at}) did nothing",
                at + 5_000
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Control for the two above (same harness, a target that differs from the address): `ArrowLeft` 12 s into the span
/// goes to 2 s into it, and the page reacts within the same one-task barrier. If this fails, the barrier is wrong, not
/// the page.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn control_arrow_left_twelve_seconds_in_reacts_within_one_task() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let at = B_START;
            let src = paused_at(f, at, 12.0, at + 12_000).await;
            let page = f.page();
            page.evaluate("document.querySelector('#live-timeline').focus()")
                .await
                .unwrap();
            press(&page, "ArrowLeft", "ArrowLeft", 37).await;
            let got = after_one_task(&page).await;
            assert_eq!(got[0], json!(format!("?t={}", at + 2_000)), "{got}");
            assert_ne!(
                got[1],
                json!(src),
                "the old clip is detached at once: {got}"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
