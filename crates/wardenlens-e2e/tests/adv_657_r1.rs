//! #657 round 1 adversary: the refused-close re-check (`Identity::on_retry_close`) must not cost the `Retry-After` floor.
//!
//! The ticket's criterion: "an Active answer keeps reconnecting with backoff"; ADR 0007 section 9 (#657 clause): "Each
//! refused attempt waits at least the `Retry-After` floor (5 s)". A refused upgrade (`429`/`503` with `Retry-After: 5`, a
//! proxy that does not pass web sockets, ...) under a valid session reads as 1006 with no frame; every second one runs the
//! re-check, which answers Active, and the link must still wait the floor before the next upgrade.
//!
//! The page's own socket is redirected (a `Proxy` over `WebSocket`, as in `adv_653_r4.rs`) to a path the server refuses, so
//! every reconnect is refused while the session stays valid. The proxy records `performance.now()` at each construction. A
//! correct link arms a timer of at least `RETRY_AFTER_MS` (5000 ms) between an unsynced 1006 close and the next
//! construction, and a timer never fires early, so the lower bound below cannot fail on a slow host (it is not a clock
//! race: only a missing wait breaks it).
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so the test is ignored and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::click;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, LiveHub, START_UNIX_MS, World, dist, password};

/// A hang guard only (TEST-5 (a)); the row itself takes about 12 s when the link is correct (1 s + 5 s + 5 s of waits).
const GUARD: Duration = Duration::from_secs(600);
/// How long the page may take to make three refused reconnects: three floors of at most 7.5 s each, plus slack.
const OPENS_WAIT: Duration = Duration::from_secs(90);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const SESSION: &str = "/api/v1/session";
const SYNCED: &str = "document.getElementById('recent-page')?.dataset.live === 'synced'";
/// The `Retry-After` floor (`event_stream::RETRY_AFTER_MS`), less 100 ms for timer rounding.
const FLOOR_MS: f64 = 4_900.0;

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_event(&EventSeed {
            id: 1,
            camera: "cam-sub",
            kind: "person",
            started_at_ms: START_UNIX_MS - 60_000,
            ended_at_ms: Some(START_UNIX_MS - 30_000),
        })
        .unwrap()
}

async fn open_recent(f: &Fixture) {
    f.open("/login?next=%2Frecent").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    f.page()
        .evaluate(
            "(() => { window.__wlOpens = []; const W = window.WebSocket; window.WebSocket = new Proxy(W, { construct(t, a) { window.__wlOpens.push(performance.now()); const args = window.__wlRedirect ? [window.__wlRedirect].concat(a.slice(1)) : a; const s = Reflect.construct(t, args); window.__wlSocket = s; return s; } }); return true; })()",
        )
        .await
        .unwrap();
    for (id, value) in [
        ("login-username", "viewer-1"),
        ("login-password", password()),
    ] {
        f.page()
            .evaluate(&format!(
                "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return e.value; }})()"
            ))
            .await
            .unwrap();
    }
    click(&f.page(), f.browser().layers(), "#login-submit").await;
    f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
    f.wait_for(SYNCED).await.unwrap();
    let proxied = f
        .page()
        .evaluate("window.__wlSocket instanceof WebSocket && window.__wlSocket.readyState === 1")
        .await
        .unwrap();
    assert_eq!(proxied, true, "the page's socket went through the proxy");
}

/// Under a valid session every reconnect upgrade is refused. The re-check runs (a session `GET`), answers Active, and the
/// next upgrade still waits the `Retry-After` floor: no two refused attempts in a row are closer than the floor.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv657r1_an_active_recheck_after_refused_upgrades_still_waits_the_retry_after_floor() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            open_recent(f).await;
            let sessions_before = f.world().requests().iter().filter(|r| r.starts_with(SESSION)).count();
            let base = f
                .page()
                .evaluate(
                    "(() => { window.__wlRedirect = location.origin.replace(/^http/, 'ws') + '/api/v1/adv657-no-such-socket'; const n = window.__wlOpens.length; window.__wlSocket.close(4000); return n; })()",
                )
                .await
                .unwrap();
            let base = usize::try_from(base.as_u64().expect("a count")).expect("a small count");
            // Three refused reconnects after the drop: with REFUSED_RECHECK_AFTER = 2 the re-check runs at the second.
            f.page()
                .wait_for_within(&format!("window.__wlOpens.length >= {}", base + 3), OPENS_WAIT)
                .await
                .unwrap();
            // The re-check went to the server and the session is valid, so the page stays signed in.
            f.world().wait_for_requests(SESSION, sessions_before + 1).await;
            let opens = f.page().evaluate("window.__wlOpens").await.unwrap();
            let opens: Vec<f64> = opens
                .as_array()
                .expect("an array")
                .iter()
                .map(|v| v.as_f64().expect("a number"))
                .collect();
            let refused = &opens[base..];
            // refused[0] follows the synced 4000 close (its own, shorter, backoff); every later attempt follows an unsynced
            // 1006 close and must wait the floor.
            for pair in refused.windows(2) {
                let gap = pair[1] - pair[0];
                assert!(
                    gap >= FLOOR_MS,
                    "a refused upgrade waits at least the Retry-After floor before the next one (ADR 0007 section 9, #657 \
                     clause; ticket: an Active answer keeps reconnecting with backoff); the gap was {gap:.0} ms; \
                     attempts after the drop at {refused:?} ms"
                );
            }
        })
        .await
        .unwrap();
        drop(hub);
    })
    .await
    .expect("the test hung");
}
