//! #631 (ADR 0007 section 9, W2 failing store, form A): the event socket's `1011` shows the Busy notice, through the real
//! Leptos bundle in a real Chrome and the real `wardenlens-api` event socket. The server closes a socket `1011` at the third
//! failed re-validation period in a row (a store error, not a revoke). `World::fail_session_revalidation` makes the
//! re-validation's own session lookup fail while every request's lookup works, so the page stays signed in and only the
//! socket's close is under test. The server's period is tokio's real 30 s timer (`World::advance` moves the fake clock, not
//! tokio's). Let `L` be the upgrade's own session lookup: the first tick is 30 s after `L`, and the `1011` comes 90 to 95 s
//! after `L` if the switch is on before that tick (about 97 s per row measured, from the page opening the socket). The test
//! reads the page time after the switch went on and asserts it is under 30 s after the page constructed the socket; `L` is
//! after the construction, so that is a true upper bound on (switch - `L`) and the switch beat the first tick. Nothing
//! sleeps: every wait is a condition on the page, under a hang guard that starts at the browser permit.
//!
//! Rows (Live `#live-busy`, Recent `#recent-busy`), each asserting:
//! - the notice is absent while the socket is healthy;
//! - the page's busy state came from close code `1011` on the first socket, and exactly one socket closed;
//! - the notice shows (link state `busy`) and the page does **not** show the login prompt (a `1011` is not a revoke);
//! - the next socket is opened no sooner than 4900 ms after the `1011` (the `Retry-After` floor, 5 s, less 100 ms for timer
//!   rounding) and exactly one reconnect happened;
//! - the notice is not cleared by the next socket opening: the second socket's frames are held in the page, and after its
//!   first frame reached the page plus three `setTimeout(0)` macrotasks the link state is still `busy` and the notice still
//!   shown (mutant S: setting `Connecting` in `EventLink::open` cleared it at the open);
//! - after the held frames are released, the first snapshot sets `synced` and clears the notice.
//!
//! The page's `WebSocket` is wrapped in a `Proxy` on the login page, before the SPA signs in (so the page never reloads), and
//! records `performance.now()` at each construction and the code and time of each `close`. It gives each socket its own
//! `onmessage` accessor and holds the second socket's frames until the test releases them. The floor, close-code and
//! single-close checks are the round 1 adversary's (`adv_631_r1.rs`): without the floor check, dropping `1011` from
//! `close_action`'s server-asked codes (a plain 0.5 to 1 s backoff) passed both rows. The hold-and-release check is the
//! round 2 adversary's (`adv_631_r2.rs`). Both are folded in here.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::click;
use serde_json::Value;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    BrowserPermit, EventSeed, Fixture, LiveHub, START_UNIX_MS, World, dist, password,
};

/// A hang guard only (TEST-5 (a)), started at the browser permit: over 10x the slowest measured run (about 97 s on a shared
/// 4-core host). The inner waits below name what timed out.
const GUARD: Duration = Duration::from_secs(1000);
/// How long the wait for the `1011` may take (90 to 95 s after `L`, the upgrade's session lookup).
const BUSY_WAIT: Duration = Duration::from_secs(300);
/// How long the wait for the reconnect may take: the backoff is the `Retry-After` floor, 5 to 7.5 s.
const RECONNECT_WAIT: Duration = Duration::from_secs(120);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
/// The `Retry-After` floor (`event_stream::RETRY_AFTER_MS`), less 100 ms for timer rounding.
const FLOOR_MS: f64 = 4_900.0;
/// The switch must go on before the server's first tick, 30 s after `L`; read after the switch, a page time under 30 s since
/// the construction bounds (switch - `L`).
const SWITCH_BOUND_MS: f64 = 30_000.0;
/// The upgrade requests of the event socket, as the request log spells them.
const SOCKET: &str = "/api/v1/events/ws";
#[derive(Clone, Copy)]
enum Page {
    Live,
    Recent,
}

impl Page {
    /// The `next` query value (percent-encoded path) that sends the login to this page.
    const fn next_param(self) -> &'static str {
        match self {
            Self::Live => "%2Flive",
            Self::Recent => "%2Frecent",
        }
    }

    const fn path(self) -> &'static str {
        match self {
            Self::Live => "/live",
            Self::Recent => "/recent",
        }
    }

    const fn ready(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Recent => "recent",
        }
    }

    /// The element whose attribute is the link state.
    const fn state_element(self) -> &'static str {
        match self {
            Self::Live => "document.getElementById('live-page')",
            Self::Recent => "document.getElementById('recent-page')",
        }
    }

    /// The link state (`synced`, `connecting`, `busy`, `signed-out`) as the page publishes it.
    fn state(self) -> String {
        let el = self.state_element();
        match self {
            Self::Live => format!("{el}?.dataset.motionFeed"),
            Self::Recent => format!("{el}?.dataset.live"),
        }
    }

    const fn notice_id(self) -> &'static str {
        match self {
            Self::Live => "live-busy",
            Self::Recent => "recent-busy",
        }
    }

    /// A condition that is true while the notice is in the document.
    fn notice_shown(self) -> String {
        format!("document.getElementById('{}') !== null", self.notice_id())
    }
}

/// The proxy: records constructions, closes and first-frame times, and holds the second socket's frames until
/// `__wlReleaseBefore(type)` (delivers the held frames before the first of that type) and `__wlReleaseAll()` (an own
/// `onmessage` accessor on each instance, so the page's handler is called only from here).
const PROXY: &str = r"(() => {
  window.__wlOpens = []; window.__wlCloses = []; window.__wlFirst = []; window.__wlHeld = []; window.__wlReleased = false;
  const W = window.WebSocket;
  window.WebSocket = new Proxy(W, { construct(t, a) {
    const idx = window.__wlOpens.length;
    window.__wlOpens.push(performance.now());
    const s = Reflect.construct(t, a);
    let h = null;
    Object.defineProperty(s, 'onmessage', { configurable: true, get() { return h; }, set(v) { h = v; } });
    s.addEventListener('message', (e) => {
      if (window.__wlFirst[idx] === undefined) { window.__wlFirst[idx] = performance.now(); }
      if (idx >= 1 && !window.__wlReleased) { window.__wlHeld.push(e); return; }
      if (typeof h === 'function') { h.call(s, e); }
    });
    if (idx >= 1) {
      window.__wlReleaseBefore = (type) => {
        const at = window.__wlHeld.findIndex((e) => JSON.parse(e.data).type === type);
        if (at < 0) { return -1; }
        for (const e of window.__wlHeld.splice(0, at)) { if (typeof h === 'function') { h.call(s, e); } }
        return at;
      };
      window.__wlReleaseAll = () => {
        window.__wlReleased = true;
        for (const e of window.__wlHeld.splice(0)) { if (typeof h === 'function') { h.call(s, e); } }
        return true;
      };
    }
    s.addEventListener('close', (e) => window.__wlCloses.push([e.code, performance.now()]));
    window.__wlSocket = s;
    return s;
  } });
  return true;
})()";

/// The world of `page`: Live has no camera (a tile would play video); Recent has one closed event.
fn world(page: Page) -> World {
    let world = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    match page {
        Page::Live => world.with_events(),
        Page::Recent => world
            .with_camera_and_sub("cam-sub", "Front door")
            .unwrap()
            .with_event(&EventSeed {
                id: 1,
                camera: "cam-sub",
                kind: "person",
                started_at_ms: START_UNIX_MS - 60_000,
                ended_at_ms: Some(START_UNIX_MS - 30_000),
            })
            .unwrap(),
    }
}

fn numbers(v: &Value) -> Vec<f64> {
    v.as_array()
        .expect("an array")
        .iter()
        .map(|n| n.as_f64().expect("a number"))
        .collect()
}

/// Signs in through the SPA's login form (so the page never reloads) with the socket proxy installed first, and waits for
/// `page` with its one socket synced.
async fn sign_in_through_the_spa(f: &Fixture, page: Page) {
    f.open(&format!("/login?next={}", page.next_param()))
        .await
        .unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    f.page().evaluate(PROXY).await.unwrap();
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
    f.wait_for(&format!("{READY} === {:?}", page.ready()))
        .await
        .unwrap();
    f.wait_for(&format!("{} === 'synced'", page.state()))
        .await
        .unwrap();
    let proxied = f
        .page()
        .evaluate("window.__wlSocket instanceof WebSocket && window.__wlSocket.readyState === 1 && window.__wlOpens.length === 1")
        .await
        .unwrap();
    assert_eq!(
        proxied, true,
        "the page's one socket went through the proxy"
    );
}

async fn location(f: &Fixture) -> String {
    f.page()
        .evaluate("location.pathname + location.search")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

fn sockets(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.starts_with(SOCKET))
        .count()
}

/// The close code, the count and the floor (the round 1 adversary's checks).
async fn assert_close_floor_and_count(f: &Fixture) {
    let opens = numbers(&f.page().evaluate("window.__wlOpens").await.unwrap());
    let closes = f.page().evaluate("window.__wlCloses").await.unwrap();
    let first_close = closes
        .as_array()
        .and_then(|c| c.first())
        .expect("the first socket closed");
    let code = first_close[0].as_u64().expect("a code");
    let closed_at = first_close[1].as_f64().expect("a time");
    assert_eq!(
        code, 1011,
        "the busy state came from the server's 1011 on the first socket; closes {closes}"
    );
    assert_eq!(
        closes.as_array().map(Vec::len),
        Some(1),
        "only the first socket closed; closes {closes}"
    );
    let reopened_at = *opens.get(1).expect("a second socket");
    let gap = reopened_at - closed_at;
    assert!(
        gap >= FLOOR_MS,
        "after a 1011 the link waits at least the Retry-After floor before the next socket (ADR 0007 section 9, \
         `close_action`: 1011 is server-asked); the gap was {gap:.0} ms; opens {opens:?}, closes {closes}"
    );
    assert_eq!(opens.len(), 2, "exactly one reconnect: {opens:?}");
    assert_eq!(sockets(f), 2, "the server saw exactly two upgrades");
}

/// The second socket's frames are held until its snapshot is among them. Every frame before the snapshot (`hello`, ...) is
/// delivered, and after three macrotasks the state is still busy and the notice still shown (neither the open nor any other
/// frame clears it); then the snapshot (and what follows) is delivered and the notice goes. The test snapshot is one
/// part (`more: false`), so there is no split to hold across (ADR 0007 section 5).
async fn assert_notice_held_until_first_snapshot(f: &Fixture, page: Page) {
    f.page()
        .wait_for_within(
            "window.__wlOpens.length >= 2 && window.__wlHeld.some((e) => JSON.parse(e.data).type === 'snapshot')",
            RECONNECT_WAIT,
        )
        .await
        .expect("timed out waiting for the reconnect's snapshot");
    let before = f
        .page()
        .evaluate("window.__wlReleaseBefore('snapshot')")
        .await
        .unwrap();
    assert!(
        before.as_i64().is_some_and(|n| n >= 1),
        "the hello (at least one frame) precedes the snapshot: {before}"
    );
    let held = f
        .page()
        .evaluate_awaited(&format!(
            "(async () => {{ for (let i = 0; i < 3; i++) {{ await new Promise((r) => setTimeout(r, 0)); }} return [{}, {}]; }})()",
            page.state(),
            page.notice_shown()
        ))
        .await
        .unwrap();
    assert_eq!(
        held,
        serde_json::json!(["busy", true]),
        "the frames before the snapshot are delivered, so the notice must stay until the snapshot is"
    );

    // The first snapshot is delivered: synced, and the notice is gone.
    assert_eq!(
        f.page().evaluate("window.__wlReleaseAll()").await.unwrap(),
        true
    );
    f.page()
        .wait_for_within(
            &format!(
                "{} === 'synced' && !({})",
                page.state(),
                page.notice_shown()
            ),
            RECONNECT_WAIT,
        )
        .await
        .expect("timed out waiting for the released snapshot to sync and clear the notice");
}

/// The socket closes `1011` (three failed re-validations): the notice shows, the page stays signed in, the link waits the
/// floor, and the reconnect's snapshot clears the notice.
async fn a_1011_shows_the_notice_and_the_next_snapshot_clears_it(page: Page) {
    let permit = BrowserPermit::acquire().await.unwrap();
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live_with_permit(permit, world(page), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in_through_the_spa(f, page).await;
            assert_eq!(sockets(f), 1, "one socket");
            f.wait_for(&format!("!({})", page.notice_shown()))
                .await
                .unwrap();
            f.world().fail_session_revalidation(true);
            // Read after the switch: (switch - construction) >= (switch - L), so under 30 s proves the first tick was beaten.
            let since_open = f
                .page()
                .evaluate("performance.now() - window.__wlOpens[0]")
                .await
                .unwrap()
                .as_f64()
                .expect("a time");
            assert!(
                since_open < SWITCH_BOUND_MS,
                "the re-validation switch went on {since_open:.0} ms after the socket was constructed, not before the first 30 s tick"
            );

            // The third failed period closes the socket 1011: the page says busy and shows the notice.
            f.page()
                .wait_for_within(
                    &format!("{} === 'busy' && {}", page.state(), page.notice_shown()),
                    BUSY_WAIT,
                )
                .await
                .expect("timed out waiting for the busy state and notice after the 1011");
            let text = f
                .page()
                .evaluate(&format!(
                    "document.getElementById('{}').textContent",
                    page.notice_id()
                ))
                .await
                .unwrap();
            assert!(
                text.as_str().unwrap().contains("Server busy, retrying"),
                "{text}"
            );
            // A 1011 is not a revoke: no login prompt, the session is alive, and the page is where it was.
            assert_eq!(location(f).await, page.path());
            assert_eq!(f.world().session_count(), 1);
            f.world().fail_session_revalidation(false);

            assert_notice_held_until_first_snapshot(f, page).await;
            assert_eq!(location(f).await, page.path(), "still on the page");
            assert_eq!(f.world().session_count(), 1);
            if matches!(page, Page::Recent) {
                assert_eq!(
                    f.page()
                        .evaluate("document.getElementById('recent-page').dataset.count")
                        .await
                        .unwrap(),
                    "1",
                    "the list stays"
                );
            }

            assert_close_floor_and_count(f).await;
        })
        .await
        .unwrap();
        drop(hub);
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_1011_on_live_shows_the_busy_notice_and_the_next_snapshot_clears_it() {
    a_1011_shows_the_notice_and_the_next_snapshot_clears_it(Page::Live).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_1011_on_recent_shows_the_busy_notice_and_the_next_snapshot_clears_it() {
    a_1011_shows_the_notice_and_the_next_snapshot_clears_it(Page::Recent).await;
}
