//! #685: the player's live-edge tick must not re-seek a stalled playhead.
//!
//! The plain hub delivers its 2 s of media and then goes silent: the buffer stops growing with the playhead running on past its end. The
//! old tick seeked the playhead (which keeps running past the end) back about five times a second, and each seek presented a frame again (`totalVideoFrames` kept rising on
//! a frozen picture). Needs Chrome and the built bundle, so it is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "test code: a missing element or a bad answer must fail the test loudly"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const TILE: &str = ".live-tile[data-camera-id=\"cam-main\"]";
const MAIN: &str = ".live-tile[data-camera-id=\"cam-main\"] .tile-video";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

/// Counts every `seeking` event of the tile's video from the moment it is called (`window.__seeks`), and keeps the page-clock
/// time of the last one (`window.__last_seek`, 0 before any).
fn count_seeks() -> String {
    format!(
        "(() => {{ const v = document.querySelector({MAIN:?}); window.__seeks = 0; window.__last_seek = 0; v.addEventListener('seeking', () => {{ window.__seeks += 1; window.__last_seek = performance.now(); }}); return true; }})()"
    )
}

/// Holds once the stall has been quiet for 500 ms of the page's clock: `stalled()` first held (recorded on the first poll that
/// sees it, `window.__stalled_at`) at least 500 ms ago and so did the last `seeking` event. `stalled()` is true from 0.1 s before
/// the end of the media, i.e. before the one seek the policy still makes at the end, so counting from the moment it holds would
/// count that seek.
fn quiet() -> String {
    let stalled = stalled();
    format!(
        "(() => {{ if (!window.__stalled_at && {stalled}) window.__stalled_at = performance.now(); const n = performance.now(); return !!window.__stalled_at && n - window.__stalled_at >= 500 && n - window.__last_seek >= 500; }})()"
    )
}

/// Holds once the stream delivered its media and stalled: buffered up to about 2 s, the playhead at (or past) its end.
fn stalled() -> String {
    format!(
        "(() => {{ const v = document.querySelector({MAIN:?}); return v.buffered.length > 0 && v.buffered.end(v.buffered.length - 1) >= 1.9 && v.buffered.end(v.buffered.length - 1) - v.currentTime < 0.1; }})()"
    )
}

/// What the page shows of the stalled tile.
fn shown() -> String {
    format!(
        "(() => {{ const v = document.querySelector({MAIN:?}); const t = document.querySelector({TILE:?}); const r = v.buffered; return {{ seeks: window.__seeks, frames: v.getVideoPlaybackQuality().totalVideoFrames, t: v.currentTime, end: r.length > 0 ? r.end(r.length - 1) : -1, ranges: [...Array(r.length).keys()].map((i) => [r.start(i), r.end(i)]), ready: v.readyState, paused: v.paused, rate: v.playbackRate, tile: t.getAttribute('data-tile-state'), stream: t.getAttribute('data-stream-state') }}; }})()"
    )
}

/// A stalled stream makes at most one more seek, however long it stays stalled (the browser test of #685), and the stall
/// stays visible by the existing rules: the picture is frozen at the end of its media and the tile keeps saying what it said
/// before (`idle`, `playing`), unchanged.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_stalled_live_stream_is_not_re_seeked_and_stays_visibly_stalled() {
    tokio::time::timeout(GUARD, async {
        let live = LiveHub::new()
            .unwrap()
            .settings(ClientClass::Local)
            .unwrap();
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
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
            let page = f.page();
            page.wait_for(&format!("!!document.querySelector({MAIN:?})")).await.unwrap();
            page.evaluate(&count_seeks()).await.unwrap();
            // The one seek of a stall is allowed, so count only once it has landed: 500 ms after the stall began and after the
            // last seek (bounded by the harness's wait cap and the test's guard).
            page.wait_for(&quiet()).await.unwrap();
            let before = page.evaluate(&shown()).await.unwrap();
            // Twenty ticks of the player (100 ms each) and a margin: a bounded wait on the page's own clock.
            page.evaluate("window.__t0 = performance.now(); true").await.unwrap();
            page.wait_for("performance.now() - window.__t0 >= 2500").await.unwrap();
            let after = page.evaluate(&shown()).await.unwrap();
            let n = |v: &serde_json::Value, k: &str| v[k].as_f64().unwrap();
            // After the quiet period nothing may seek and no frame may be decoded: measured on this page (Chrome 158), the
            // frame count stays where the stall left it (6) and the playhead runs on without decoding.
            assert_eq!(
                n(&after, "seeks") - n(&before, "seeks"),
                0.0,
                "the stalled playhead was re-seeked: {before} then {after}"
            );
            assert_eq!(
                n(&after, "frames") - n(&before, "frames"),
                0.0,
                "a frozen picture was decoded again: {before} then {after}"
            );
            // The stall stays visible by the existing rules, which add nothing of their own: the picture is frozen (no new frame
            // above), the buffer did not grow, and the tile says what it said before. (Measured: the playhead itself runs on
            // past the end of the media at 1 s/s, with `readyState` 4 and no `waiting` event, which is why a re-seek was ever
            // needed; it is not asserted, as it depends on whether anything watches the video's frames.)
            assert_eq!(after["end"], before["end"], "the stream was not stalled: {before} then {after}");
            assert_eq!(after["tile"], before["tile"], "the tile state changed by itself: {after}");
            assert_eq!(after["stream"], before["stream"], "the stream state changed by itself: {after}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
