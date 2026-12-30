//! Adversary round 1 of #685, kept (browser side). Needs Chrome and the built bundle (`#[ignore]`d, run by `scripts/gate-ui`).
//!
//! 1. The old policy, re-created in page script on top of the new one, is caught by `stall_685`'s own bound, so that test
//!    can fail on the old behaviour without rebuilding the old bundle.
//! 2. A stall longer than the 10 s trim window keeps the newest media buffered (the trim is relative to the newest end).

#![expect(
    clippy::unwrap_used,
    reason = "test code: a missing element or a bad answer must fail the test loudly"
)]

mod common;

use common::GUARD;
use serde_json::json;
use std::time::Duration;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, START_GUARD, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const MAIN: &str = ".live-tile[data-camera-id=\"cam-main\"] .tile-video";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

/// The hang guard of the long-stall test. Its idle runtime is about 24 s (22 s of stall on the page's clock, measured
/// 23.6 s with the fixture start) and 27.0-27.5 s under a load of 20-25; 360 s is over 13x the loaded figure. The 60 s that
/// [`GUARD`] gives a test are under 3x.
const LONG_GUARD: Duration = START_GUARD.saturating_add(Duration::from_secs(360));

fn listen() -> String {
    format!(
        "(() => {{ const v = document.querySelector({MAIN:?}); window.__ev = {{ waiting: 0, seeking: 0, stalled: 0, log: [] }}; for (const k of ['waiting', 'seeking', 'stalled']) v.addEventListener(k, () => {{ window.__ev[k] += 1; window.__ev.log.push([k, performance.now(), v.currentTime]); }}); return true; }})()"
    )
}

fn stalled() -> String {
    format!(
        "(() => {{ const v = document.querySelector({MAIN:?}); return v.buffered.length > 0 && v.buffered.end(v.buffered.length - 1) >= 1.9 && v.buffered.end(v.buffered.length - 1) - v.currentTime < 0.1; }})()"
    )
}

fn sample() -> String {
    format!(
        "(() => {{ const v = document.querySelector({MAIN:?}); const r = v.buffered; return {{ t: v.currentTime, end: r.length ? r.end(r.length - 1) : -1, ready: v.readyState, paused: v.paused, seeking: v.seeking, frames: v.getVideoPlaybackQuality().totalVideoFrames, ev: window.__ev }}; }})()"
    )
}

async fn open_live(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f.page().evaluate_awaited(&format!(
        "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
    )).await.unwrap();
    assert_eq!(status, 200);
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    f.page()
        .wait_for(&format!("!!document.querySelector({MAIN:?})"))
        .await
        .unwrap();
}

async fn start() -> Fixture {
    let live = LiveHub::new()
        .unwrap()
        .settings(ClientClass::Local)
        .unwrap();
    Fixture::start_live(world(), dist::load_default().unwrap(), live)
        .await
        .unwrap()
}

/// The old policy (seek to `end - 0.15` whenever the playhead is outside the buffered ranges or more than 1 s behind),
/// re-created as a page interval on top of the new player. It counts seeks over 2.5 s after the stall (it does not use
/// `quiet()`), and `stall_685`'s bound (no seek in that window) catches it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_old_policy_re_created_in_the_page_breaks_stall_685s_bound() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            page.evaluate(&listen()).await.unwrap();
            page.wait_for(&stalled()).await.unwrap();
            page.evaluate(&format!(
                "(() => {{ const v = document.querySelector({MAIN:?}); window.__old = setInterval(() => {{ const r = v.buffered; if (!r.length) return; const end = r.end(r.length - 1); const t = v.currentTime; let inside = false; for (let i = 0; i < r.length; i++) if (t >= r.start(i) && t <= r.end(i)) inside = true; if (!inside || end - t > 1.0) v.currentTime = Math.max(end - 0.15, r.start(r.length - 1)); }}, 100); return true; }})()"
            )).await.unwrap();
            let before = page.evaluate(&sample()).await.unwrap();
            page.evaluate("window.__t0 = performance.now(); true").await.unwrap();
            page.wait_for("performance.now() - window.__t0 >= 2500").await.unwrap();
            let after = page.evaluate(&sample()).await.unwrap();
            let seeks = after["ev"]["seeking"].as_f64().unwrap() - before["ev"]["seeking"].as_f64().unwrap();
            assert!(seeks > 1.0, "the old policy made {seeks} seeks: stall_685's bound could not tell it apart: {before} then {after}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// What the picture shows: the mean of the RGB channels of the current frame drawn to a canvas (-1 with nothing to draw).
fn picture() -> String {
    format!(
        "(() => {{ const v = document.querySelector({MAIN:?}); const r = v.buffered; const c = document.createElement('canvas'); c.width = 32; c.height = 18; const x = c.getContext('2d'); let mean = -1; try {{ x.drawImage(v, 0, 0, 32, 18); const d = x.getImageData(0, 0, 32, 18).data; let s = 0; for (let i = 0; i < d.length; i += 4) s += d[i] + d[i + 1] + d[i + 2]; mean = s / (d.length / 4 * 3); }} catch (e) {{ mean = -2; }} return {{ t: v.currentTime, ranges: r.length, end: r.length ? r.end(r.length - 1) : -1, ready: v.readyState, w: v.videoWidth, mean, ev: window.__ev }}; }})()"
    )
}

/// The live-edge tick trims media more than `KEEP_BEHIND` (10 s) before `currentTime` every 10 s. Before #685 the policy held a
/// stalled playhead at the end of its media, so the last frames were never trimmed. Since then the playhead (with nothing
/// watching its frames, as in production) runs on past the end at 1 s/s: 20 s into a stall it is more than 10 s past the
/// media, and a trim relative to the playhead alone removes **all** of it (measured: 0 ranges after 22 s). The trim is now
/// relative to `min(currentTime, newest buffered end)`: after a stall of more than two trim periods the tile still has a
/// buffered range, and its end is unchanged. Idle runtime about 24 s, so the guard is [`LONG_GUARD`] (360 s and the start of Chrome, over 10x the loaded runtime).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_long_stall_keeps_the_frozen_picture_buffered() {
    tokio::time::timeout(LONG_GUARD, async {
        let f = start().await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            page.evaluate(&listen()).await.unwrap();
            page.wait_for(&stalled()).await.unwrap();
            let before = page.evaluate(&picture()).await.unwrap();
            // Two trim periods (the trim runs on tick 100, 200, ... of the pipe) and a margin, on the page's own clock.
            // (Two waits: one `wait_for` is capped at the harness's 20 s.)
            page.evaluate("window.__t0 = performance.now(); true")
                .await
                .unwrap();
            page.wait_for("performance.now() - window.__t0 >= 11000")
                .await
                .unwrap();
            page.wait_for("performance.now() - window.__t0 >= 22000")
                .await
                .unwrap();
            let after = page.evaluate(&picture()).await.unwrap();
            assert_eq!(
                after["end"], before["end"],
                "the media of the frozen picture was removed: {before} then {after}"
            );
            assert!(
                after["ranges"].as_f64().unwrap() >= 1.0,
                "nothing is buffered any more: {after}"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
