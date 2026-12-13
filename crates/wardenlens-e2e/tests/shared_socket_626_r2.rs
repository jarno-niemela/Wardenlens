//! #626 round 2 (ADR 0007 section 9, S13 and S12): the leader's beat and its step-down when the page freezes, and a follower
//! that hears nothing from its leader. The same kind of scripted participant as `shared_socket_626.rs` (the harness adopts one
//! page, ADR 0011 section 3 item 7).
//!
//! No wall clock: the page's 5 s timers (`BEAT_INTERVAL_MS`: the leader's beat loop and the follower's silence check) are
//! **captured** (`window.setTimeout` wraps a 5000 ms timer, the 200 ms grace timer of S8, the 250 ms park timer of S14 and the
//! 4000 ms ping deadline of S13, registered after `__r2.arm()`), and the test fires them; the page's
//! monotonic clock (`performance.now`) is moved by `__r2.skew`, so "25 s of silence" is an assignment. Rows:
//! - the leader page posts a `beat` each time its timer fires, and a `freeze` of its page makes it relay `close 1001`, release
//!   the lock (a release: no park timer is held, the lock is free) and close the channel it opened and the real socket (S13);
//! - an acked follower that hears a beat is not silent; one that hears nothing for the silence posts a `ping` and, with no
//!   message back by the deadline, closes its channel and rejoins as after any close (S13, S12);
//! - a leader that never beats on a timer but answers a `ping` keeps its follower joined for as long as the test cares to
//!   skew the clock (S13: the leader's timer alone is not the evidence);
//! - a hidden tab's leader that is dropped lets go of the lock at once and parks nothing (S14);
//! - a follower whose takeover grant came and whose page then goes before the grace period ran out still closes its channel (S12).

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
    seen: [], handled: 0, held: [], armed: false, answerPings: false, sockets: [], skew: 0, release: null, channel: null, tag: null, name: null, lead: null, pageChannels: [],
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
        // A leader that never beats on a timer but answers a ping from its handler.
        if (r2.lead !== null && r2.answerPings && m && m.k === 'ping' && m.s === r2.tag) {{ r2.post(r2.env({{ k: 'beat', lead: r2.lead }})); }}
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
    // Whether the lock is free at this instant (a hold parked for its timer is not).
    async lockFreeNow() {{
      return await navigator.locks.request(r2.name, {{ ifAvailable: true }}, (lock) => lock !== null);
    }},
  }};
  const W = window.WebSocket;
  window.WebSocket = new Proxy(W, {{ construct(t, a) {{
    const ws = Reflect.construct(t, a);
    if (String(a[0]).includes('/api/v1/events/ws')) {{
      const rec = {{ closed: false, clean: null, code: null }};
      // The close event of a page socket fires when the server's close frame has come back: the server has seen the close.
      ws.addEventListener('close', (e) => {{ rec.closed = true; rec.clean = e.wasClean; rec.code = e.code; }});
      r2.sockets.push(rec);
    }}
    return ws;
  }} }});
  window.setTimeout = function (f, ms, ...a) {{
    if (r2.armed && (ms === 5000 || ms === 200 || ms === 250 || ms === 4000) && typeof f === 'function') {{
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

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_leader_page_beats_and_steps_down_when_its_page_freezes() {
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
            // The page leads. Its beat timer is held: no beat until the test fires it, then one per firing (S13).
            f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
            assert_eq!(
                eval(f, "__r2.count('beat')").await,
                0,
                "no beat before the timer"
            );
            assert_eq!(eval(f, "__r2.fire(5000)").await, 1);
            f.wait_for("__r2.count('beat') === 1").await.unwrap();
            assert_eq!(
                eval(f, "__r2.seen.find((m) => m.k === 'beat').s === __r2.tag").await,
                true,
                "the beat is of the group"
            );
            f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
            assert_eq!(eval(f, "__r2.fire(5000)").await, 1);
            f.wait_for("__r2.count('beat') === 2").await.unwrap();
            // The page freezes: the leader relays close 1001, releases the lock and closes its channel.
            assert_eq!(eval(f, "__r2.count('close')").await, 0);
            f.page()
                .evaluate("document.dispatchEvent(new Event('freeze')); true")
                .await
                .unwrap();
            f.wait_for("__r2.seen.some((m) => m && m.k === 'close' && m.code === 1001)")
                .await
                .unwrap();
            // A release, not a park: no park timer is held, and the lock is free at once while any timer would still be held.
            assert_eq!(
                eval(f, "__r2.pending(250)").await,
                0,
                "a park timer was started"
            );
            assert_eq!(
                eval(f, "__r2.lockFreeNow()").await,
                true,
                "the lock is not free while the (captured) park timer has not fired"
            );
            assert_eq!(
                eval(f, "__r2.pageChannels[0].closed").await,
                true,
                "the leader's channel is closed"
            );
            // The real socket closed too, and the server answered its close frame.
            f.wait_for("__r2.sockets[0].closed === true").await.unwrap();
            assert_eq!(
                eval(f, "__r2.sockets[0].clean").await,
                true,
                "the server saw the close"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_follower_that_hears_nothing_for_the_silence_closes_its_channel_and_rejoins() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__r2.lead('1111111111111111')").await, true);
            f.page().evaluate("__r2.arm()").await.unwrap();
            go_recent(f).await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'"))
                .await
                .unwrap();
            f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
            assert_eq!(
                eval(f, "__r2.pageChannels.length").await,
                1,
                "the follower's channel"
            );
            let closed = "__r2.pageChannels[0].closed";
            // 5 s after the last message of the leader (its ack): not silent.
            f.page().evaluate("__r2.skew = 5000; true").await.unwrap();
            assert_eq!(eval(f, "__r2.fire(5000)").await, 1);
            f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
            assert_eq!(eval(f, closed).await, false, "5 s is not silence");
            // A beat of the leader at 8 s restarts the count: at 26 s, 18 s after it (and 26 s after the ack), the follower is
            // still not silent. Only a beat that the follower timed explains that.
            f.page().evaluate("__r2.skew = 8000; true").await.unwrap();
            f.page()
                .evaluate("__r2.post(__r2.env({ k: 'beat', lead: '1111111111111111' })); true")
                .await
                .unwrap();
            // The beat arrives asynchronously: move the clock only after the page has handled it (the count is of the page's own
            // handler, so the page timed the beat at 8 s).
            f.wait_for("__r2.handled >= 1").await.unwrap();
            f.page().evaluate("__r2.skew = 26000; true").await.unwrap();
            assert_eq!(eval(f, "__r2.fire(5000)").await, 1);
            f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
            assert_eq!(
                eval(f, closed).await,
                false,
                "18 s after a beat is not silence"
            );
            // The beat was heard at 8 s: at 60 s, 52 s after it, the follower asks (a ping) and still follows: the leader's timer
            // alone is not the evidence.
            f.page().evaluate("__r2.skew = 60000; true").await.unwrap();
            assert_eq!(eval(f, "__r2.fire(5000)").await, 1);
            f.wait_for("__r2.count('ping') === 1").await.unwrap();
            f.wait_for("__r2.pending(4000) >= 1").await.unwrap();
            assert_eq!(
                eval(f, closed).await,
                false,
                "a ping is out, the leader may still answer"
            );
            // Nothing came back by the deadline (4 s of the follower's clock): the leader is gone. The channel is closed and the
            // page rejoins as after any close.
            f.page().evaluate("__r2.skew = 64000; true").await.unwrap();
            assert_eq!(eval(f, "__r2.fire(4000)").await, 1);
            f.wait_for(closed).await.unwrap();
            f.wait_for("__r2.pageChannels.length >= 2").await.unwrap();
            f.wait_for("__r2.count('join') >= 2").await.unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'"))
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_follower_dropped_during_the_grace_period_closes_its_channel() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__r2.lead('1111111111111111')").await, true);
            f.page().evaluate("__r2.arm()").await.unwrap();
            go_recent(f).await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'"))
                .await
                .unwrap();
            assert_eq!(
                eval(f, "__r2.pageChannels.length").await,
                1,
                "the follower's channel"
            );
            // The leader's lock goes: the follower's queued request is granted and its grace timer is held (not fired).
            f.page().evaluate("__r2.release(); true").await.unwrap();
            f.wait_for("__r2.pending(200) >= 1").await.unwrap();
            assert_eq!(
                eval(f, "__r2.pageChannels[0].closed").await,
                false,
                "still inside the grace period"
            );
            // The page goes to Settings, which has no event link: the instance is dropped inside the grace period.
            f.page()
                .evaluate("document.querySelector('nav.nav a[href=\"/settings\"]').click()")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'settings'"))
                .await
                .unwrap();
            assert_eq!(
                eval(f, "__r2.pageChannels[0].closed").await,
                true,
                "the dropped follower left its channel open"
            );
            assert_eq!(
                eval(f, "__r2.pending(200)").await,
                1,
                "the grace timer is still held: the drop did it, not the timer"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_leaders_close_after_the_grant_closes_the_channel_at_once() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__r2.lead('1111111111111111')").await, true);
            f.page().evaluate("__r2.arm()").await.unwrap();
            go_recent(f).await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'")).await.unwrap();
            // The grant comes first (the grace timer is held), then the leader's real close: the page shows Busy.
            f.page().evaluate("__r2.release(); true").await.unwrap();
            f.wait_for("__r2.pending(200) >= 1").await.unwrap();
            f.page()
                .evaluate("__r2.post(__r2.env({ k: 'close', lead: '1111111111111111', code: 1011 })); true")
                .await
                .unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.live === 'busy'")).await.unwrap();
            // The channel is closed now, not when the page reconnects and drops this instance (0.5 s or more later).
            assert_eq!(eval(f, "__r2.pageChannels[0].closed").await, true, "the channel stays open after the close");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_follower_whose_leader_answers_pings_but_never_beats_stays_joined() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__r2.lead('1111111111111111')").await, true);
            f.page()
                .evaluate("__r2.answerPings = true; __r2.arm()")
                .await
                .unwrap();
            go_recent(f).await;
            f.wait_for(&format!("{PAGE}?.dataset.live === 'synced'"))
                .await
                .unwrap();
            f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
            assert_eq!(
                eval(f, "__r2.pageChannels.length").await,
                1,
                "the follower's channel"
            );
            // The scripted leader sends no timed beat at all. At 25 s, 50 s, 80 s and 120 s of the page's clock the follower asks
            // once, hears the leader at once, and stays: its channel is open, it joined once and nobody reconnected.
            for (n, at) in [(1, 25_000), (2, 50_000), (3, 80_000), (4, 120_000)] {
                f.page()
                    .evaluate(&format!("__r2.skew = {at}; true"))
                    .await
                    .unwrap();
                assert_eq!(eval(f, "__r2.fire(5000)").await, 1, "tick {n}");
                f.wait_for(&format!("__r2.count('ping') === {n}"))
                    .await
                    .unwrap();
                // The answer is handled by the page (no timer of the leader is involved), then the deadline timer runs out.
                f.wait_for(&format!("__r2.handled >= {n}")).await.unwrap();
                f.wait_for("__r2.pending(4000) >= 1").await.unwrap();
                assert_eq!(eval(f, "__r2.fire(4000)").await, 1);
                f.wait_for("__r2.pending(5000) >= 1").await.unwrap();
                assert_eq!(
                    eval(f, "__r2.pageChannels[0].closed").await,
                    false,
                    "at {at} ms"
                );
            }
            assert_eq!(
                eval(f, "__r2.pageChannels.length").await,
                1,
                "nobody rejoined"
            );
            assert_eq!(eval(f, "__r2.count('join')").await, 1, "one join in all");
            assert_eq!(
                eval(f, "__r2.handled").await,
                4,
                "the page heard only the answers to its pings"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_hidden_tabs_leader_that_is_dropped_lets_go_of_the_lock_at_once() {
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
            // The tab is hidden (the page reads `document.visibilityState`): a timer of it would run late, so no hold is parked.
            f.page()
                .evaluate("Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); true")
                .await
                .unwrap();
            f.page()
                .evaluate("document.querySelector('nav.nav a[href=\"/settings\"]').click()")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'settings'")).await.unwrap();
            f.wait_for("__r2.seen.some((m) => m && m.k === 'close' && m.code === 1001)")
                .await
                .unwrap();
            assert_eq!(eval(f, "__r2.pending(250)").await, 0, "a hidden tab's leader parked its lock");
            assert_eq!(eval(f, "__r2.lockFreeNow()").await, true, "the lock is held");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
