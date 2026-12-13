//! Adversary round 2 for #626 (PR #688 at ee6bf44): the leader's step-down on `pagehide`, what a stepped-down leader still
//! does, and the parked lock of S14 in the real bundle. The same scripted participant and timer capture as
//! `shared_socket_626_r2.rs` (5000 and 200 ms timers), plus the 250 ms park timer (`PARK_MS`), held after `__r2.arm()` and
//! fired by the test: no wall clock orders any step.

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
  const PN = performance.now.bind(performance);
  const r2 = {{
    seen: [], handled: 0, held: [], armed: false, skew: 0, release: null, channel: null, tag: null, name: null, lead: null, pageChannels: [],
    hello: '{{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}}',
    ev: (id) => ({{ id, camera: 'cam-sub', kind: 'person', sources: ['onvif'], started_at: T0 - 30000 + id, ended_at: null,
      end_reason: null, truncated: false }}),
    snapshot: (seq, ids) => JSON.stringify({{ v: 1, type: 'snapshot', seq, events: ids.map((i) => r2.ev(i)), more: false }}),
    env: (o) => JSON.stringify(Object.assign({{ v: 1, s: r2.tag }}, o)),
    post: (text) => r2.channel.postMessage(text),
    arm() {{ r2.armed = true; return true; }},
    fire(ms) {{
      const due = r2.held.filter((t) => t.ms === ms);
      r2.held = r2.held.filter((t) => t.ms !== ms);
      for (const t of due) {{ t.f(...t.a); }}
      return due.length;
    }},
    pending(ms) {{ return r2.held.filter((t) => t.ms === ms).length; }},
    count(k) {{ return r2.seen.filter((m) => m && m.k === k).length; }},
    async tagOfSession() {{
      const body = await (await fetch('/api/v1/session')).json();
      r2.tag = fnv(body.csrf_token);
      r2.name = 'wardenlens.events.' + r2.tag;
      return r2.tag;
    }},
    listen() {{
      r2.channel = new BC(r2.name);
      r2.channel.onmessage = (e) => {{
        let m = null;
        try {{ m = JSON.parse(e.data); }} catch (_) {{ return; }}
        r2.seen.push(m);
        if (r2.lead !== null && m && m.k === 'join' && m.s === r2.tag) {{ r2.reply(m.from); }}
      }};
    }},
    reply(to) {{
      const f = (text) => r2.post(r2.env({{ k: 'frame', lead: r2.lead, to, text }}));
      r2.post(r2.env({{ k: 'ack', lead: r2.lead, to }}));
      f(r2.hello);
      f(r2.snapshot(7, [77]));
    }},
    async lead(id) {{
      await r2.tagOfSession();
      r2.lead = id;
      const granted = await new Promise((resolve) => {{
        navigator.locks.request(r2.name, {{ ifAvailable: true }}, (lock) => {{
          resolve(lock !== null);
          return lock === null ? undefined : new Promise((r) => {{ r2.release = r; }});
        }});
      }});
      if (granted) {{ r2.listen(); }}
      return granted;
    }},
    async follow(id) {{
      await r2.tagOfSession();
      r2.listen();
      r2.post(r2.env({{ k: 'join', from: id }}));
      return r2.name;
    }},
    async lockFree() {{
      return await new Promise((resolve) => navigator.locks.request(r2.name, () => resolve(true)));
    }},
  }};
  window.setTimeout = function (f, ms, ...a) {{
    if (r2.armed && (ms === 5000 || ms === 200 || ms === 250) && typeof f === 'function') {{
      r2.held.push({{ f, ms, a }});
      return 0;
    }}
    return ST(f, ms, ...a);
  }};
  performance.now = () => PN() + r2.skew;
  window.BroadcastChannel = new Proxy(BC, {{ construct(t, a) {{
    const c = Reflect.construct(t, a);
    const rec = {{ name: a[0], closed: false }};
    const close = c.close.bind(c);
    c.close = () => {{ rec.closed = true; close(); }};
    // The page's own handler, wrapped: `handled` counts the beats it has finished handling (no sleeping to wait for it).
    let handler = null;
    c.addEventListener('message', (e) => {{
      if (handler === null) {{ return; }}
      handler(e);
      try {{ if (JSON.parse(e.data).k === 'beat') {{ r2.handled += 1; }} }} catch (_) {{}}
    }});
    Object.defineProperty(c, 'onmessage', {{ configurable: true, get: () => handler, set: (fn) => {{ handler = fn; }} }});
    r2.pageChannels.push(rec);
    return c;
  }} }});
  const W = window.WebSocket;
  r2.opens = 0;
  window.WebSocket = new Proxy(W, {{ construct(t, a) {{ if (String(a[0]).includes('/api/v1/events/ws')) {{ r2.opens += 1; }} return Reflect.construct(t, a); }} }});
  r2.heldNames = async () => (await navigator.locks.query()).held.map((l) => l.name).filter((n) => n === r2.name).length;
  window.__r2 = r2;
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

async fn go_recent(f: &Fixture) {
    f.page()
        .evaluate("document.querySelector('nav.nav a[href=\"/recent\"]').click()")
        .await
        .unwrap();
    f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
}

async fn eval(f: &Fixture, js: &str) -> Value {
    f.page().evaluate_awaited(js).await.unwrap()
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

/// S13: `pagehide` (kept in the back-forward cache or not) makes a leader step down exactly as `freeze` does: `close 1001` to
/// the group, the lock released, its channel closed, and its own page reconnects (a new upgrade). The PR's rows dispatch only
/// `freeze`.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_leader_page_steps_down_on_pagehide() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(
                eval(f, "__r2.tagOfSession().then(() => { __r2.listen(); return true; })").await,
                true
            );
            go_recent(f).await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            assert_eq!(eval(f, "__r2.opens").await, 1, "the page leads");
            assert_eq!(eval(f, "__r2.heldNames()").await, 1, "the page holds the lock");
            f.page()
                .evaluate("window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true })); true")
                .await
                .unwrap();
            f.wait_for("__r2.seen.some((m) => m && m.k === 'close' && m.code === 1001)")
                .await
                .unwrap();
            assert_eq!(
                eval(f, "__r2.pageChannels[0].closed").await,
                true,
                "the stepped-down leader's channel is closed"
            );
            // Its page reconnects as after any close, and leads again (the lock was free when it asked).
            f.wait_for("__r2.opens >= 2").await.unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            assert_eq!(eval(f, "__r2.heldNames()").await, 1, "one holder again");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// S13 race: a leader that froze stops beating, answers no `join` and relays no frame of its old connection after its
/// `close`, even when a join and a live event of the server are in flight at the freeze.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_frozen_leader_sends_nothing_after_its_close() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(
                eval(f, "__r2.tagOfSession().then(() => { __r2.listen(); return true; })").await,
                true
            );
            f.page().evaluate("__r2.arm()").await.unwrap();
            go_recent(f).await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
            // A join is posted and the page freezes in the same task: the join is delivered after the step-down.
            f.page()
                .evaluate("__r2.post(__r2.env({ k: 'join', from: '2222222222222222' })); document.dispatchEvent(new Event('freeze')); true")
                .await
                .unwrap();
            f.world()
                .open_event(&EventSeed {
                    id: 5,
                    camera: "cam-sub",
                    kind: "person",
                    started_at_ms: START_UNIX_MS - 1_000,
                    ended_at_ms: None,
                })
                .unwrap();
            f.wait_for("__r2.seen.some((m) => m && m.k === 'close' && m.code === 1001)")
                .await
                .unwrap();
            let old = eval(f, "__r2.seen.find((m) => m && m.k === 'close').lead").await;
            // The old beat timer fires: nothing more of the old leader.
            let fired = eval(f, "__r2.fire(5000)").await;
            // The page reconnects (a new instance, a new id) and gets the event; by then anything the old one would post is posted.
            f.wait_for("__r2.opens >= 2").await.unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            f.wait_for("document.querySelector('.event-card[data-event-id=\"5\"]') !== null").await.unwrap();
            // A message posted now arrives after anything already posted: the new leader acks it.
            f.page()
                .evaluate("__r2.post(__r2.env({ k: 'join', from: '3333333333333333' })); true")
                .await
                .unwrap();
            f.wait_for("__r2.seen.some((m) => m && m.k === 'ack' && m.to === '3333333333333333')")
                .await
                .unwrap();
            let after = eval(
                f,
                &format!(
                    "JSON.stringify((() => {{ const i = __r2.seen.findIndex((m) => m && m.k === 'close'); return __r2.seen.slice(i + 1).filter((m) => m && m.lead === {old}); }})())"
                ),
            )
            .await;
            assert_eq!(
                after,
                Value::String("[]".to_owned()),
                "messages of the old leader after its close (beat timers fired: {fired})"
            );
            assert_eq!(
                eval(f, "__r2.seen.some((m) => m && m.k === 'ack' && m.to === '2222222222222222')").await,
                false,
                "a join read after the step-down was answered"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// S14: Recent to Live in the leader tab. The Live link adopts the parked hold and leads; when the park timer of the dropped
/// Recent leader then fires, the lock must stay held by the Live leader (only a hold nobody took is let go), and the new
/// leader (a new id) answers a join.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_adopted_hold_stays_held_after_the_park_timer_and_the_new_leader_serves() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(
                eval(
                    f,
                    "__r2.tagOfSession().then(() => { __r2.listen(); return true; })"
                )
                .await,
                true
            );
            f.page().evaluate("__r2.arm()").await.unwrap();
            go_recent(f).await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'"))
                .await
                .unwrap();
            assert_eq!(eval(f, "__r2.opens").await, 1);
            go(f, "/live", "live").await;
            f.wait_for("__r2.opens >= 2").await.unwrap();
            f.wait_for("__r2.seen.some((m) => m && m.k === 'close' && m.code === 1001)")
                .await
                .unwrap();
            assert_eq!(
                eval(f, "__r2.count('join')").await,
                0,
                "the Live link joined nobody"
            );
            f.wait_for("__r2.pending(250) >= 1").await.unwrap();
            assert_eq!(eval(f, "__r2.fire(250)").await, 1);
            assert_eq!(
                eval(f, "__r2.heldNames()").await,
                1,
                "the park timer of the dropped leader let go of the lock the Live leader adopted"
            );
            let old = eval(f, "__r2.seen.find((m) => m && m.k === 'close').lead").await;
            f.page()
                .evaluate("__r2.post(__r2.env({ k: 'join', from: '2222222222222222' })); true")
                .await
                .unwrap();
            f.wait_for("__r2.seen.some((m) => m && m.k === 'ack' && m.to === '2222222222222222')")
                .await
                .unwrap();
            let lead = eval(f, "__r2.seen.find((m) => m && m.k === 'ack').lead").await;
            assert_ne!(lead, old, "the Live link is a new leader");
            // Back to Recent and then to Settings: the last hold nobody adopts is let go by its timer, and only then.
            go(f, "/settings", "settings").await;
            f.wait_for("__r2.pending(250) >= 1").await.unwrap();
            assert_eq!(eval(f, "__r2.heldNames()").await, 1, "parked, still held");
            assert_eq!(eval(f, "__r2.fire(250)").await, 1);
            assert_eq!(eval(f, "__r2.lockFree()").await, true, "the lock is free");
            assert_eq!(eval(f, "__r2.heldNames()").await, 0);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
