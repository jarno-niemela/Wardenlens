//! An attack on round 2 of the page with the false-alarm filter (task #912) in a real Chrome: the user leaves for the page of
//! another camera while a retry is under way, and its answer comes late.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so the test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click, focus, press_enter};
use serde_json::{Value, json};
use wardenlens_core::motion::NotAnalysed;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, dist, password};

/// Reads of cam-a fail, then are held until `__go()`. Errors of the page are kept.
const SHIM: &str = "(() => {
  const real = window.fetch;
  window.__fail = true; window.__errors = []; window.__go = null;
  const error = console.error;
  console.error = (...a) => { window.__errors.push(a.map(String).join(' ')); error(...a); };
  window.addEventListener('error', (e) => window.__errors.push(String(e.message)));
  window.addEventListener('unhandledrejection', (e) => window.__errors.push(String(e.reason)));
  window.fetch = async (...a) => {
    const url = typeof a[0] === 'string' ? a[0] : a[0].url;
    if (!url.endsWith('/cam-a/motion-mask')) return real(...a);
    if (window.__fail) throw new TypeError('gone');
    const answer = await real(...a);
    await new Promise((go) => { window.__go = () => { go(); return true; }; });
    window.__late = true;
    return answer;
  };
  return true;
})()";

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn wait(f: &Fixture, condition: &str) {
    f.wait_for(condition).await.unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_retry_that_ends_after_the_page_was_left_changes_nothing_on_the_next_one() {
    let world = World::new()
        .with_user("admin-1", Role::Admin)
        .and_then(|w| w.with_camera("cam-a", "Garden"))
        .and_then(|w| w.with_camera("cam-b", "Garage"))
        .and_then(|w| w.with_mask("cam-a"))
        .and_then(|w| w.with_mask("cam-b"))
        .unwrap();
    world
        .change_mask("cam-a", |mask| {
            mask.not_analysed = Some(NotAnalysed::WarmingUp);
        })
        .unwrap();
    tokio::time::timeout(GUARD, async {
        let f = Fixture::start(world, dist::load_default().unwrap()).await.unwrap();
        f.run(async |f| {
            f.open("/login").await.unwrap();
            wait(f, "document.documentElement.getAttribute('data-wl-ready') === 'login'").await;
            let body = json!({ "username": "admin-1", "password": password() }).to_string();
            let status = f
                .page()
                .evaluate_awaited(&format!("fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"))
                .await
                .unwrap();
            assert_eq!(status, 200, "the login");
            f.open("/cameras").await.unwrap();
            wait(f, "document.documentElement.getAttribute('data-wl-ready') === 'cameras'").await;
            eval(f, SHIM).await;
            let link = |id: &str| format!("li[data-camera-id=\"{id}\"] [data-hook=\"camera-filter\"]");
            click(&f.page(), f.browser().layers(), &link("cam-a")).await;
            wait(f, "!!document.getElementById('filter-retry')").await;
            eval(f, "(() => { window.__fail = false; return true; })()").await;
            focus(f, "#filter-retry").await;
            press_enter(&f.page()).await;
            wait(f, "window.__go !== null").await;

            click(&f.page(), f.browser().layers(), ".filter-back a").await;
            wait(f, &format!("!!document.querySelector({:?})", link("cam-b"))).await;
            click(&f.page(), f.browser().layers(), &link("cam-b")).await;
            let shown = "document.getElementById('filter-page')?.dataset.cameraId === 'cam-b' && document.getElementById('filter-state')?.dataset.state === 'learning'";
            wait(f, shown).await;
            focus(f, "#filter-switch").await;

            let before = f.world().requests().len();
            eval(f, "window.__go()").await;
            wait(f, "window.__late === true").await;
            eval(f, "(() => { document.dispatchEvent(new Event('visibilitychange')); return true; })()").await;
            // The switch of the new page still works.
            press_enter(&f.page()).await;
            wait(f, "document.getElementById('filter-change')?.dataset.change === 'saved'").await;
            assert_eq!(eval(f, &format!("!!({shown})")).await, false, "it is off now");
            assert_eq!(eval(f, "document.getElementById('filter-state').dataset.state").await, "off");
            assert_eq!(eval(f, "document.activeElement.id").await, "filter-switch");
            assert_eq!(eval(f, "window.__errors.filter((e) => !e.includes('gone'))").await, json!([]));
            let after = f.world().requests();
            let late = after.iter().skip(before).filter(|path| path.contains("cam-a"));
            assert_eq!(late.count(), 0, "nobody asks for the camera that was left");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
