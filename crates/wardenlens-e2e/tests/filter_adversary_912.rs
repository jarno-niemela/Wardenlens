//! An attack on the page with the false-alarm filter of a camera (task #912) in a real Chrome: a slow read that ends after the
//! conflict of a later press. The page's answers are held and let go one by one, in the order in which they came.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so the test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::motion::{AreaMark, AreasEdit, FilterSwitch, NotAnalysed};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, dist, password};

const CHANGE: &str = "document.getElementById('filter-change')?.dataset.change";

/// Holds every answer to a read of the filter; `__free()` lets the oldest go.
const HOLD: &str = "(() => {
  const real = window.fetch;
  window.__held = []; window.__reads = 0;
  window.__free = () => { const go = window.__held.shift(); if (go) go(); return true; };
  window.fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : input.url;
    const method = (init && init.method) || input.method || 'GET';
    const answer = await real(input, init);
    if (!url.endsWith('/motion-mask') || method !== 'GET') return answer;
    window.__reads += 1;
    await new Promise((go) => window.__held.push(go));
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
async fn a_slow_read_that_ends_after_a_conflict_does_not_keep_the_page_reading_for_ever() {
    let world = World::new()
        .with_user("admin-1", Role::Admin)
        .and_then(|w| w.with_camera("cam-a", "Garden"))
        .and_then(|w| w.with_mask("cam-a"))
        .unwrap();
    // The service has just started: the page looks again every 3 s.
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
            f.open("/cameras/cam-a/filter").await.unwrap();
            wait(f, "document.getElementById('filter-switch') !== null").await;
            eval(f, HOLD).await;
            wait(f, "window.__held.length === 1").await;

            // Another admin draws an area, and the user presses while the look of the page is still on its way.
            f.world()
                .change_mask("cam-a", |mask| {
                    mask.edit(&AreasEdit::new([(AreaMark::Added, 3, 4)], FilterSwitch::On).unwrap());
                })
                .unwrap();
            click(&f.page(), f.browser().layers(), "#filter-switch").await;
            wait(f, "window.__held.length === 2").await;
            assert_eq!(eval(f, CHANGE).await, "outdated");

            // The old answer, then the new one, and so on: the second one tells the page all it needs.
            for _ in 0..10 {
                wait(f, "window.__held.length > 0").await;
                eval(f, "window.__free()").await;
                wait(f, &format!("window.__held.length > 0 || {CHANGE} === 'ask-again'")).await;
                if eval(f, CHANGE).await == "ask-again" {
                    return;
                }
            }
            let reads = eval(f, "window.__reads").await;
            let change = eval(f, CHANGE).await;
            panic!("after 10 answers the page still says {change} and has sent {reads} reads without a pause");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
