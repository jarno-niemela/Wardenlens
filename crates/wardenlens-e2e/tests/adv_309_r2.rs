//! Adversary round 2 for #309: does the seek after attach really move `currentTime`? The PR's browser tests assert the
//! clip request and `data-playhead` only, both of which the page sets from the time asked for whether or not the
//! `<video>` honours the seek. Here the `<video>`'s own `currentTime`, read on the first frame with metadata, says
//! where playback began. Loopback only, an
//! ephemeral port, no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Run, START_UNIX_MS, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const A_START: i64 = START_UNIX_MS - 1_800_000;

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_recordings(
            "cam-sub",
            &[Run {
                ago_ms: 1_800_000,
                segments: 30,
            }],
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

/// Opens `/live/cam-sub?t=<A_START + into_ms>` and returns `(clip start, currentTime)` read on the first animation
/// frame on which the clip's metadata is loaded.
async fn position_at_metadata(into_ms: i64) -> (i64, i64, f64) {
    let hub = LiveHub::new().unwrap();
    let ui = dist::load_default().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    let f = Fixture::start_live(world(), ui, live).await.unwrap();
    let t = A_START.checked_add(into_ms).unwrap();
    let mut out = None;
    f.run(async |f| {
        sign_in(f).await;
        f.open(&format!("/live/cam-sub?t={t}")).await.unwrap();
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        f.set_view(1280, Theme::Light).await.unwrap();
        let page = f.page();
        page.wait_for(
            "(() => { const v = document.querySelector('#live-full-video'); const b = document.querySelector('#live-playback'); return !!v && !!b && !!b.dataset.clipStart && v.src.startsWith('blob:') && v.readyState >= 1; })()",
        )
        .await
        .unwrap();
        let got = page
            .evaluate(
                "(() => { const v = document.querySelector('#live-full-video'); const b = document.querySelector('#live-playback'); return [Number(b.dataset.clipStart), v.currentTime]; })()",
            )
            .await
            .unwrap();
        out = Some((
            t,
            got.get(0).and_then(serde_json::Value::as_i64).unwrap(),
            got.get(1).and_then(serde_json::Value::as_f64).unwrap(),
        ));
    })
    .await
    .unwrap();
    out.unwrap()
}

/// A time 700 ms into a fragment: the clip starts at the fragment, and the player must seek 0.7 s into it, so the
/// `<video>`'s position once its metadata is loaded is there, not at 0. (`played` is no evidence: Chrome reports the
/// range from 0 even after the start-position seek.)
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_clip_starts_playing_at_the_time_asked_for_not_at_the_fragment() {
    tokio::time::timeout(GUARD, async {
        let (t, clip_start, at) = position_at_metadata(20_700).await;
        let want = f64::from(i32::try_from(t - clip_start).unwrap()) / 1000.0;
        assert!(want >= 0.3, "precondition: the time is {want} s into the clip (clip start {clip_start})");
        assert!(
            at >= want - 0.1 && at <= want + 0.3,
            "the <video> was at {at} s once its metadata loaded; the time asked for is {want} s into the clip"
        );
    })
    .await
    .expect("the test hung");
}

/// Control for the test above: a time on a fragment boundary needs no seek, and the position read at the same moment
/// is near 0, so the reading above is not late by the 0.7 s it checks.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_position_is_read_before_playback_moves_it() {
    tokio::time::timeout(GUARD, async {
        let (t, clip_start, at) = position_at_metadata(20_000).await;
        assert_eq!(t, clip_start, "the time is a fragment start");
        assert!(
            at < 0.3,
            "the <video> was at {at} s for a clip asked for from its first fragment"
        );
    })
    .await
    .expect("the test hung");
}
