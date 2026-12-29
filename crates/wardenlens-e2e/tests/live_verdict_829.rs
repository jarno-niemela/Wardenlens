//! False alarms on the live grid (task #829, ADR 0017 section 7), through the real bundle in a real Chrome and the real
//! `wardenlens-api` events list, socket and recap over the fake world. Synthetic data, loopback only, no sleeps: every wait is a
//! condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so the test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::events::{FilterReason, Verdict};
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, Run, START_UNIX_MS, Theme, World, dist, password,
};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const MIN: i64 = 60_000;
const T0: i64 = START_UNIX_MS;
/// An event inside the recording, which starts 10 minutes before `T0`; it is over for less than the recent-motion window.
const STARTED: i64 = T0 - 9 * MIN - 54_000;
const ENDED: i64 = T0 - 9 * MIN - 30_000;
const STREAK: Verdict = Verdict::Filtered(FilterReason::Streak);

/// What every tile says, in the order shown: camera, motion, outline.
const TILES: &str = "[...document.querySelectorAll('.live-tile')].sort((a, b) => a.dataset.position - b.dataset.position).map((t) => `${t.dataset.cameraId} ${t.dataset.motion} ${getComputedStyle(t).outlineStyle}`).join()";
/// Writes down every motion state the tiles take from now on.
const WATCH: &str = "(() => { window.__seen = []; window.__recent_at = 0; new MutationObserver((all) => { for (const m of all) { window.__seen.push(`${m.target.dataset.cameraId} ${m.target.dataset.motion}`); if (m.target.dataset.motion === 'recent') window.__recent_at = performance.now(); } }).observe(document.getElementById('live-page'), { attributes: true, attributeFilter: ['data-motion'], subtree: true }); return true; })()";
const QUIET: &str = "cam-1 idle none,cam-2 idle none,cam-3 idle none";

fn motion(id: u64, camera: &'static str, start: i64) -> EventSeed<'static> {
    EventSeed {
        id,
        camera,
        kind: "motion",
        started_at_ms: start,
        ended_at_ms: None,
    }
}

fn world() -> World {
    let run = Run {
        ago_ms: 10 * MIN,
        segments: 30,
    };
    let mut world = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    for (id, name) in [("cam-1", "One"), ("cam-2", "Two"), ("cam-3", "Three")] {
        world = world.with_camera(id, name).unwrap();
    }
    world
        .with_recordings("cam-2", &[run])
        .unwrap()
        .with_events()
}

async fn shows(f: &Fixture, tiles: &str) {
    f.wait_for(&format!("{TILES} === {tiles:?}")).await.unwrap();
}

fn recaps(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.contains("/recap"))
        .count()
}

async fn sign_in_and_open(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let login = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    f.wait_for("document.getElementById('live-page')?.dataset.motionFeed === 'synced'")
        .await
        .unwrap();
}

/// One event's life on the grid: it waits, is drawn, is a false alarm, and turns out real after its close. A second event is judged
/// a false alarm at once and never touches its tile, while the timeline of its camera stays without a mark.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_false_alarm_leaves_the_grid_as_it_was_and_a_real_one_comes_back() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let ui = dist::load_default().unwrap();
        let f = Fixture::start_live(world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in_and_open(f).await;
            let page = f.page();
            shows(f, QUIET).await;
            page.evaluate(WATCH).await.unwrap();

            // Not judged in time: it is drawn as any other. Then it is a false alarm, and later over.
            f.world().open_judged_event(&motion(1, "cam-2", STARTED), Verdict::Pending).unwrap();
            shows(f, "cam-2 active solid,cam-1 idle none,cam-3 idle none").await;
            f.world().judge_event(1, STREAK).unwrap();
            shows(f, QUIET).await;
            f.world().close_event(1, ENDED).unwrap();

            // Judged at once: never drawn. The messages come in order, so when 3 is there 2 has been handled.
            f.world().open_judged_event(&motion(2, "cam-3", T0 - 2_000), Verdict::Pending).unwrap();
            f.world().judge_event(2, STREAK).unwrap();
            f.world().open_event(&motion(3, "cam-1", T0 - 1_000)).unwrap();
            shows(f, "cam-1 active solid,cam-2 idle none,cam-3 idle none").await;
            assert_eq!(
                page.evaluate("window.__seen.join()").await.unwrap(),
                "cam-2 active,cam-2 idle,cam-1 active"
            );
            assert_eq!(recaps(f), 0, "a false alarm has no recap");

            // It turns out real after its close: the outline, the place and the recap come.
            f.world().judge_event(1, Verdict::Real).unwrap();
            shows(f, "cam-1 active solid,cam-2 recent dashed,cam-3 idle none").await;
            f.wait_for("document.querySelector('.live-tile[data-camera-id=\"cam-2\"]').dataset.recap === 'playing'")
                .await
                .unwrap();
            assert_eq!(recaps(f), 1);
            // Asked for a second after the news, when the server has stored the verdict. (A slow page only waits longer.)
            let waited = page
                .evaluate("performance.getEntriesByType('resource').find((e) => e.name.includes('/recap')).startTime - window.__recent_at > 500")
                .await
                .unwrap();
            assert_eq!(waited, true);

            // A page that loads shows what is still being judged. What the server no longer lists when the page looks again, some
            // seconds later, was a false alarm: the tile is let go although no message said so.
            f.world().open_judged_event(&motion(4, "cam-3", STARTED), Verdict::Pending).unwrap();
            f.world().close_event(4, ENDED).unwrap();
            f.open("/live").await.unwrap();
            shows(f, "cam-1 active solid,cam-2 recent dashed,cam-3 recent dashed").await;
            f.world().delete_event(4);
            shows(f, "cam-1 active solid,cam-2 recent dashed,cam-3 idle none").await;

            // The full-screen timeline: a mark for the real event, none for the false alarm.
            for (camera, marks) in [("cam-1", 1), ("cam-3", 0)] {
                f.open(&format!("/live/{camera}")).await.unwrap();
                f.wait_for(&format!("{READY} === 'live' && document.getElementById('live-timeline')?.dataset.recordings === 'ready' && document.getElementById('live-page')?.dataset.motionFeed === 'synced'"))
                    .await
                    .unwrap();
                f.wait_for(&format!("document.querySelectorAll('#live-timeline .timeline-event').length === {marks}"))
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
