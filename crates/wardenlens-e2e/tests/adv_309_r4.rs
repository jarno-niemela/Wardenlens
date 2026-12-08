//! Adversary round 4 for #309: the reload nonce. A control whose target is the time the address already holds bumps
//! `reloads`, which the load effect tracks. Attacks: a same-spot click while the page waits out a `Retry-After` (the
//! old pass is asleep, then wakes: it must do nothing), a same-spot click after each refusal kind (`404`, `500`, `422`),
//! a double click (two loads in a row on the same time), and `Go live` (never a bump). Loopback only, an ephemeral port,
//! no sleeps: the page's own `fetch` is wrapped to inject one refusal, and `setTimeout` of the retry wait is captured so
//! the test fires it by hand (no clock decides anything).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Run, Session, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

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

async fn start() -> (Fixture, LiveHub) {
    let hub = LiveHub::new().unwrap();
    let ui = dist::load_default().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    let f = Fixture::start_live(world(), ui, live).await.unwrap();
    (f, hub)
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

async fn open_full(f: &Fixture) {
    f.open("/live/cam-sub").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.wait_for("document.querySelector('#live-timeline')?.dataset.recordings === 'ready'")
        .await
        .unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
}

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

/// Wraps the page's `fetch`: the first clip request is answered `status` with `headers` (no body), every other request
/// goes to the real route. `window.__clipCalls()` counts the clip requests the page made (injected or not). Also
/// captures every `setTimeout` of exactly `captured_ms` into `window.__timers` instead of scheduling it.
async fn inject(page: &Session, status: u16, headers: &str, captured_ms: u32) {
    page.evaluate(&format!(
        r"(() => {{
  const real = window.fetch.bind(window);
  let calls = 0;
  window.__clipCalls = () => calls;
  window.fetch = (input, init) => {{
    const url = typeof input === 'string' ? input : input.url;
    if (url.includes('/clip?')) {{
      calls += 1;
      if (calls === 1) {{
        return Promise.resolve(new Response(null, {{ status: {status}, headers: {headers} }}));
      }}
    }}
    return real(input, init);
  }};
  const realTimeout = window.setTimeout.bind(window);
  window.__timers = [];
  window.setTimeout = (cb, ms, ...rest) => {{
    if (ms === {captured_ms}) {{ window.__timers.push(cb); return 0; }}
    return realTimeout(cb, ms, ...rest);
  }};
  return true;
}})()"
    ))
    .await
    .unwrap();
}

async fn state(page: &Session) -> serde_json::Value {
    page.evaluate("document.querySelector('#live-playback').dataset.clipState")
        .await
        .unwrap()
}

/// One macrotask later: `[location.search, video src, clip state, clip calls]`.
async fn after_one_task(page: &Session) -> serde_json::Value {
    page.evaluate_awaited(
        "new Promise((r) => setTimeout(r, 0)).then(() => [location.search, document.querySelector('#live-full-video').getAttribute('src') ?? '', document.querySelector('#live-playback').dataset.clipState, window.__clipCalls()])",
    )
    .await
    .unwrap()
}

/// A `503` with `Retry-After: 60` (the longest the page waits out) leaves the page "loading" while the retry sleeps.
/// A click on the same spot then must play at once, and when the sleeping pass wakes it must do nothing: no clip request,
/// no change of the clip that plays.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_same_spot_click_while_a_retry_waits_plays_now_and_the_old_retry_stays_quiet() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f).await;
            let page = f.page();
            inject(&page, 503, "{ 'Retry-After': '60' }", 60_000).await;
            click(&page, f.browser().layers(), ".timeline-span").await;
            page.wait_for("window.__timers.length === 1").await.unwrap();
            assert_eq!(state(&page).await, json!("loading"), "the retry is waiting");
            let t = page.evaluate("location.search").await.unwrap();

            click(&page, f.browser().layers(), ".timeline-span").await;
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'none' && !!document.querySelector('#live-playback').dataset.clipStart")
                .await
                .unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(page.evaluate("location.search").await.unwrap(), t);
            assert_eq!(page.evaluate("window.__clipCalls()").await.unwrap(), json!(2));
            let before = after_one_task(&page).await;

            // The old pass wakes up.
            page.evaluate("(() => { window.__timers.splice(0).forEach((cb) => cb()); return true; })()")
                .await
                .unwrap();
            let after = after_one_task(&page).await;
            let after2 = after_one_task(&page).await;
            assert_eq!(after, before, "the woken retry changed the page");
            assert_eq!(after2, before, "the woken retry changed the page");
            assert_eq!(f.world().clip_requests().len(), 1, "only the second click reached the route");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

async fn same_spot_after(status: u16, headers: &str, want: &str) {
    let (f, _hub) = start().await;
    f.run(async |f| {
        sign_in(f).await;
        open_full(f).await;
        let page = f.page();
        inject(&page, status, headers, u32::MAX).await;
        click(&page, f.browser().layers(), ".timeline-span").await;
        page.wait_for(&format!(
            "document.querySelector('#live-playback').dataset.clipState === {want:?}"
        ))
        .await
        .unwrap();
        let t = page.evaluate("location.search").await.unwrap();
        click(&page, f.browser().layers(), ".timeline-span").await;
        page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'none' && !!document.querySelector('#live-playback').dataset.clipStart")
            .await
            .unwrap();
        page.wait_for(&plays("#live-full-video")).await.unwrap();
        assert_eq!(page.evaluate("location.search").await.unwrap(), t);
        assert_eq!(f.world().clip_requests().len(), 1);
    })
    .await
    .unwrap();
}

/// "No recording" (`404`) then the same spot again: asked again, plays.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_same_spot_click_after_no_recording_retries() {
    tokio::time::timeout(GUARD, same_spot_after(404, "{}", "no-recording"))
        .await
        .expect("the test hung");
}

/// "Failed" (`500`) then the same spot again: asked again, plays.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_same_spot_click_after_a_failure_retries() {
    tokio::time::timeout(GUARD, same_spot_after(500, "{}", "failed"))
        .await
        .expect("the test hung");
}

/// "Unplayable" (`422`) then the same spot again: asked again, plays.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_same_spot_click_after_unplayable_retries() {
    tokio::time::timeout(GUARD, same_spot_after(422, "{}", "unplayable"))
        .await
        .expect("the test hung");
}

/// A double click on a span: two loads of the same time in a row. The page ends up playing that time, not stuck
/// "loading", and the address is the click's.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_double_click_on_a_span_plays() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f).await;
            let page = f.page();
            // Both clicks inside one evaluation: the second lands while the first request is in flight.
            page.evaluate(
                "(() => { const s = document.querySelector('.timeline-svg'); const r = document.querySelector('.timeline-span').getBoundingClientRect(); const o = { bubbles: true, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 }; s.dispatchEvent(new MouseEvent('click', o)); s.dispatchEvent(new MouseEvent('click', o)); return true; })()",
            )
            .await
            .unwrap();
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'none' && !!document.querySelector('#live-playback').dataset.clipStart")
                .await
                .unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            let search = page.evaluate("location.search").await.unwrap();
            assert!(search.as_str().unwrap().starts_with("?t="), "{search}");
            let start: i64 = page
                .evaluate("Number(document.querySelector('#live-playback').dataset.clipStart)")
                .await
                .unwrap()
                .as_i64()
                .unwrap();
            let t: i64 = search.as_str().unwrap()[3..].parse().unwrap();
            assert!(start <= t, "clip {start} starts after the address {t}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// `Go live` from a clip that plays: no reload of the clip (go(None) never bumps), the clip is detached and the live
/// request runs.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn go_live_from_a_playing_clip_loads_no_clip() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_full(f).await;
            let page = f.page();
            inject(&page, 200, "{}", u32::MAX).await;
            // The first clip call is answered by the injected empty 200: refused for no length, "failed".
            click(&page, f.browser().layers(), ".timeline-span").await;
            page.wait_for("document.querySelector('#live-playback').dataset.clipState === 'failed'")
                .await
                .unwrap();
            click(&page, f.browser().layers(), ".timeline-span").await;
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            let calls = page.evaluate("window.__clipCalls()").await.unwrap();
            let clip_src = page
                .evaluate("document.querySelector('#live-full-video').getAttribute('src')")
                .await
                .unwrap();
            click(&page, f.browser().layers(), "#live-go-live").await;
            page.wait_for("location.search === '' && document.querySelector('#live-full').dataset.view === 'live'")
                .await
                .unwrap();
            let got = after_one_task(&page).await;
            assert_eq!(got[3], calls, "Go live asked for a clip");
            assert_eq!(got[2], json!("none"));
            // The live stream's `MediaSource` is a `blob:` URL too: only the clip's own URL must be gone.
            assert_ne!(got[1], clip_src, "the clip is still attached after Go live: {got}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
