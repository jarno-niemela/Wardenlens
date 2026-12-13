//! Adversary round 1 for #626 (PR #688 at e3599d7): the shared event socket in the real bundle, with the same kind of
//! scripted participant as `shared_socket_626.rs` (the harness forbids a second target, ADR 0011 section 3 item 7).
//!
//! The page's own timers of `event_share` (`JOIN_TIMEOUT_MS` 3000, `LEADER_GONE_GRACE_MS` 200) are **captured**, not waited
//! for: `window.setTimeout` is wrapped so that a 3000 or 200 ms timer registered after `__adv.arm()` is held and fired by the
//! test. So the order of the page's steps is chosen by the test, never by a clock.
//!
//! Rows:
//! - a follower whose channel gets the leader's broadcast `hello` before the leader reads its `join` is still served: the join
//!   timer, fired by the test, must not open a socket of its own (S4, S6, S11);
//! - a follower whose takeover grant comes before the leader's real `close` (the order S8 allows) must close its channel when
//!   the instance goes (S12), so no handler of a dropped instance stays on the group;
//! - one tab that goes from Recent to Live (S12's "one instance per connection") becomes leader again at once, without a join
//!   to nobody and a takeover through its own lock (measured: the upgrade of the Live grid comes within a bound of the click).

#![expect(
    clippy::unwrap_used,
    clippy::too_many_lines,
    reason = "integration-test helpers outside #[test] fns (clippy.toml's in-test allowances do not reach them), and one JavaScript participant kept in one string"
)]

mod common;

use std::time::Duration;

use serde_json::Value;
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, START_UNIX_MS, World, dist, password};

/// A hang guard only (TEST-5 (a)).
const GUARD: Duration = Duration::from_secs(300);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('recent-page')";

fn lib(t0: i64) -> String {
    format!(
        r#"(() => {{
  const T0 = {t0};
  const fnv = (s) => {{
    let h = 0xcbf29ce484222325n;
    for (const b of new TextEncoder().encode(s)) {{ h ^= BigInt(b); h = (h * 0x100000001b3n) & 0xffffffffffffffffn; }}
    return h.toString(16).padStart(16, '0');
  }};
  const BC = window.BroadcastChannel;
  const ST = window.setTimeout.bind(window);
  const adv = {{
    seen: [], errors: [], pageChannels: [], held: [], armed: false, release: null, channel: null, tag: null, name: null,
    lead: null, helloFirst: false, opens: [],
    hello: '{{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}}',
    ev: (id) => ({{ id, camera: 'cam-sub', kind: 'person', sources: ['onvif'], started_at: T0 - 30000 + id, ended_at: null,
      end_reason: null, truncated: false }}),
    snapshot: (seq, ids) => JSON.stringify({{ v: 1, type: 'snapshot', seq, events: ids.map((i) => adv.ev(i)), more: false }}),
    env: (o) => JSON.stringify(Object.assign({{ v: 1, s: adv.tag }}, o)),
    post: (text) => adv.channel.postMessage(text),
    arm() {{ adv.armed = true; return true; }},
    fire(ms) {{
      const due = adv.held.filter((t) => t.ms === ms);
      adv.held = adv.held.filter((t) => t.ms !== ms);
      for (const t of due) {{ t.f(...t.a); }}
      return due.length;
    }},
    pending(ms) {{ return adv.held.filter((t) => t.ms === ms).length; }},
    async tagOfSession() {{
      const body = await (await fetch('/api/v1/session')).json();
      adv.tag = fnv(body.csrf_token);
      adv.name = 'wardenlens.events.' + adv.tag;
      return adv.tag;
    }},
    listen() {{
      adv.channel = new BC(adv.name);
      adv.channel.onmessage = (e) => {{
        let m = null;
        try {{ m = JSON.parse(e.data); }} catch (_) {{ return; }}
        adv.seen.push(m);
        if (adv.lead !== null && m && m.k === 'join' && m.s === adv.tag) {{ adv.reply(m.from); }}
      }};
    }},
    reply(to) {{
      const f = (text) => adv.post(adv.env({{ k: 'frame', lead: adv.lead, to, text }}));
      // A leader whose socket delivered `hello` while this join was in flight: the broadcast comes first.
      if (adv.helloFirst) {{ adv.post(adv.env({{ k: 'frame', lead: adv.lead, text: adv.hello }})); }}
      adv.post(adv.env({{ k: 'ack', lead: adv.lead, to }}));
      f(adv.hello);
      f(adv.snapshot(7, [77]));
    }},
    async lead(id) {{
      await adv.tagOfSession();
      adv.lead = id;
      const granted = await new Promise((resolve) => {{
        navigator.locks.request(adv.name, {{ ifAvailable: true }}, (lock) => {{
          resolve(lock !== null);
          return lock === null ? undefined : new Promise((r) => {{ adv.release = r; }});
        }});
      }});
      if (granted) {{ adv.listen(); }}
      return granted;
    }},
    async pendingLocks() {{
      return (await navigator.locks.query()).pending.filter((l) => l.name === adv.name).length;
    }},
  }};
  window.setTimeout = function (f, ms, ...a) {{
    if (adv.armed && (ms === 3000 || ms === 200) && typeof f === 'function') {{
      adv.held.push({{ f, ms, a }});
      return 0;
    }}
    return ST(f, ms, ...a);
  }};
  window.BroadcastChannel = new Proxy(BC, {{ construct(t, a) {{
    const c = Reflect.construct(t, a);
    const rec = {{ name: a[0], closed: false }};
    const close = c.close.bind(c);
    c.close = () => {{ rec.closed = true; close(); }};
    adv.pageChannels.push(rec);
    return c;
  }} }});
  window.addEventListener('error', (e) => {{ adv.errors.push(String(e.message)); }});
  const W = window.WebSocket;
  window.WebSocket = new Proxy(W, {{ construct(t, a) {{ if (String(a[0]).includes('/api/v1/events/ws')) {{ adv.opens.push(performance.now()); }} return Reflect.construct(t, a); }} }});
  window.__adv = adv;
  return true;
}})()"#
    )
}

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
            started_at_ms: START_UNIX_MS - 600_000,
            ended_at_ms: Some(START_UNIX_MS - 590_000),
        })
        .unwrap()
}

async fn start() -> Fixture {
    Fixture::start(world(), dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn on_settings(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = serde_json::json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
    f.open("/settings").await.unwrap();
    f.wait_for(&format!("{READY} === 'settings'"))
        .await
        .unwrap();
    f.page().evaluate(&lib(START_UNIX_MS)).await.unwrap();
}

async fn go(f: &Fixture, path: &str, ready: &str) {
    f.page()
        .evaluate(&format!(
            "document.querySelector('nav.nav a[href=\"{path}\"]').click()"
        ))
        .await
        .unwrap();
    f.wait_for(&format!("{READY} === '{ready}'")).await.unwrap();
}

async fn eval(f: &Fixture, js: &str) -> Value {
    f.page().evaluate_awaited(js).await.unwrap()
}

fn upgrades(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.starts_with("/api/v1/events/ws"))
        .count()
}

fn card(id: u64) -> String {
    format!("document.querySelector('.event-card[data-event-id=\"{id}\"]') !== null")
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_follower_served_after_a_broadcast_hello_does_not_open_its_own_socket() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__adv.lead('1111111111111111')").await, true);
            f.page().evaluate("__adv.helloFirst = true; __adv.arm()").await.unwrap();
            go(f, "/recent", "recent").await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            f.wait_for(&card(77)).await.unwrap();
            assert_eq!(upgrades(f), 0, "a follower makes no upgrade");
            // The join timer runs out now (the test fires it): the leader answered, so nothing happens.
            f.wait_for("__adv.pending(3000) >= 1").await.unwrap();
            assert_eq!(eval(f, "__adv.fire(3000)").await, 1);
            assert_eq!(
                eval(f, "__adv.opens.length").await,
                0,
                "the follower was acked and served, yet its join timer opened a socket of its own (S4/S11)"
            );
            assert_eq!(upgrades(f), 0, "an acked follower makes no upgrade");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_follower_whose_grant_came_before_the_leaders_close_closes_its_channel() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__adv.lead('1111111111111111')").await, true);
            f.page().evaluate("__adv.arm()").await.unwrap();
            go(f, "/recent", "recent").await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            f.wait_for(&card(77)).await.unwrap();
            // The follower's join timer is irrelevant here: drop it unfired (an acked follower ignores it anyway).
            f.wait_for("__adv.pending(3000) >= 1").await.unwrap();
            assert_eq!(eval(f, "__adv.held = __adv.held.filter((t) => t.ms !== 3000); 0").await, 0);
            assert_eq!(eval(f, "__adv.pageChannels.length").await, 1, "the follower's channel");
            assert_eq!(eval(f, "__adv.pendingLocks()").await, 1, "the follower's queued takeover request");
            // The leader releases the lock; the browser grants the follower's queued request (S8) and its grace timer is held.
            f.page().evaluate("__adv.release(); true").await.unwrap();
            f.wait_for("__adv.pending(200) >= 1").await.unwrap();
            // Then the leader's real close arrives (the browser does not order the two, S8): the page shows Busy.
            f.page()
                .evaluate("__adv.post(__adv.env({ k: 'close', lead: '1111111111111111', code: 1011 })); true")
                .await
                .unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.live === 'busy'")).await.unwrap();
            assert_eq!(eval(f, "__adv.fire(200)").await, 1);
            // After its backoff the page reconnects: the old instance is dropped, and the page leads now.
            f.wait_for("__adv.opens.length >= 1").await.unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            // Any message on the group now reaches every channel still listening.
            f.page()
                .evaluate("__adv.post(__adv.env({ k: 'join', from: '5555555555555555' })); true")
                .await
                .unwrap();
            f.wait_for("__adv.seen.some((m) => m && m.k === 'ack' && m.to === '5555555555555555')")
                .await
                .unwrap();
            let errors = eval(f, "JSON.stringify(__adv.errors)").await;
            let channels = eval(f, "JSON.stringify(__adv.pageChannels)").await;
            assert_eq!(
                eval(f, "__adv.pageChannels[0].closed").await,
                true,
                "the dropped follower instance left its channel open (S12): {channels}; uncaught errors: {errors}"
            );
            assert_eq!(eval(f, "__adv.errors.length").await, 0, "uncaught errors: {errors}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Recent to Live in one tab: the Recent link (the leader) is dropped and the Live grid's link opens. The Live link must lead
/// at once: a `join` to nobody means it lost its own lock to itself, and its first connection then ends only through the
/// takeover path (a close 1001 of an unsynced connection, so the Retry-After floor of 5 s) or the join timeout (3 s).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn one_tab_going_from_recent_to_live_leads_again_at_once() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__adv.tagOfSession().then(() => { __adv.listen(); return true; })").await, true);
            go(f, "/recent", "recent").await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            assert_eq!(eval(f, "__adv.opens.length").await, 1, "the Recent page leads");
            f.page().evaluate("window.__t = performance.now(); true").await.unwrap();
            go(f, "/live", "live").await;
            f.wait_for("__adv.opens.length >= 2").await.unwrap();
            let gap = eval(f, "__adv.opens[1] - window.__t").await.as_f64().unwrap();
            let joins = eval(f, "JSON.stringify(__adv.seen.filter((m) => m && m.k === 'join'))").await;
            assert_eq!(
                eval(f, "__adv.seen.filter((m) => m && m.k === 'join').length").await,
                0,
                "the Live link joined a group with no leader (its own released lock was still held): {joins}; its upgrade came {gap} ms after the click"
            );
            assert!(gap < 2_000.0, "the Live grid's upgrade came {gap} ms after the click");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
