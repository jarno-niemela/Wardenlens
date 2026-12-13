//! #626 (ADR 0007 section 9, "One event socket for all tabs"): the Recent page's event socket is shared through a Web Lock
//! and a `BroadcastChannel`, through the real Leptos bundle in a real Chrome and the real `wardenlens-api` event socket.
//!
//! The harness adopts one page and refuses every other target (ADR 0011 section 3 item 7), so a second real tab cannot be
//! opened here. The other tab is **scripted in the same document**: the web page's own JavaScript is the second participant
//! of the group's lock and channel, speaking the wire protocol of `event_share` byte for byte. A Web Lock and a channel are
//! shared by every context of an origin, so the SPA cannot tell a scripted participant from a tab (the SPA's code under test
//! is `shared_socket.rs` and `event_link.rs`, unchanged between the two). A real two-tab run is a follow-up (it needs the
//! harness to create a target: an ADR 0011 change).
//!
//! The group is found from the lock: its name is `wardenlens.events.<tag>`, `tag` the FNV-1a hash of the session's CSRF token
//! (`event_share::session_tag`), which the page reads from `GET /api/v1/session`. Rows:
//! - **follower**: a scripted leader holds the lock before the page opens its link. The page joins (no upgrade reaches the
//!   server), shows the leader's replay and live frames, drops every hostile message (another group's tag, a wrong version,
//!   not JSON, an oversized one, a frame for another follower, a frame of another leader) and shows Busy on a relayed `1011`
//!   and rejoins after its backoff (S3, S5, S6, S7);
//! - **takeover**: the leader's lock is released with no `close`; the page reconnects as after any close, becomes the leader,
//!   makes exactly one upgrade within `TAKEOVER_BOUND_MS` of the release and requeries the list (S8, S9);
//! - **fallback**: without `navigator.locks` the page opens its own socket (S11);
//! - **leader**: the page holds the lock and makes the one upgrade; a scripted follower gets an `ack`, the replay of the server's
//!   `hello` and snapshot and a live event; garbage on the channel is ignored; and when the page leaves, the follower gets the
//!   leader's `close` and the lock is free (S1 to S5, S12).
//!
//! Nothing sleeps: every wait is a condition on the page, under a hang guard. Needs a Chrome and the built bundle
//! (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, START_UNIX_MS, World, dist, password};

/// A hang guard only (TEST-5 (a)); the longest row waits one `Retry-After` floor (5 to 7.5 s) for a rejoin.
const GUARD: Duration = Duration::from_secs(300);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('recent-page')";
const SOCKET: &str = "/api/v1/events/ws";
/// ADR 0007 section 9, S8: the leader's lock is released, the page waits `LEADER_GONE_GRACE_MS` (200 ms) and its backoff
/// (0.5 to 1 s for a connection that has not failed before), then makes the upgrade. The bound adds scheduling.
const TAKEOVER_BOUND_MS: f64 = 4_000.0;
/// The `Retry-After` floor less 100 ms for timer rounding (`event_stream::RETRY_AFTER_MS`).
const FLOOR_MS: f64 = 4_900.0;

/// The scripted participant: the protocol of `event_share` in JavaScript (an independent implementation of the framing, so a
/// divergence of the Rust from the ADR shows here). `__wl.seen` holds every message of the group's channel other than the
/// participant's own.
fn lib(t0: i64) -> String {
    format!(
        r#"(() => {{
  const T0 = {t0};
  const fnv = (s) => {{
    let h = 0xcbf29ce484222325n;
    for (const b of new TextEncoder().encode(s)) {{ h ^= BigInt(b); h = (h * 0x100000001b3n) & 0xffffffffffffffffn; }}
    return h.toString(16).padStart(16, '0');
  }};
  const ev = (id, end) => ({{ id, camera: 'cam-sub', kind: 'person', sources: ['onvif'], started_at: T0 - 30000 + id,
    ended_at: end, end_reason: end === null ? null : 'stopped', truncated: false }});
  const wl = {{
    seen: [], release: null, channel: null, tag: null, name: null, id: null, lead: null,
    hello: '{{"v":1,"type":"hello","epoch":"0123456789abcdef","server_time":1}}',
    snapshot: (seq, ids) => JSON.stringify({{ v: 1, type: 'snapshot', seq, events: ids.map((i) => ev(i, null)), more: false }}),
    event: (seq, change, id, end) => JSON.stringify({{ v: 1, type: 'event', seq, change, event: ev(id, end) }}),
    env: (o, tag) => JSON.stringify(Object.assign({{ v: 1, s: tag === undefined ? wl.tag : tag }}, o)),
    post: (text) => wl.channel.postMessage(text),
    async tagOfSession() {{
      const body = await (await fetch('/api/v1/session')).json();
      wl.tag = fnv(body.csrf_token);
      wl.name = 'wardenlens.events.' + wl.tag;
      return wl.tag;
    }},
    async held() {{
      return (await navigator.locks.query()).held.map((l) => l.name).filter((n) => n.startsWith('wardenlens.events.'));
    }},
    listen(id) {{
      wl.id = id;
      wl.channel = new BroadcastChannel(wl.name);
      wl.channel.onmessage = (e) => {{
        let m = null;
        try {{ m = JSON.parse(e.data); }} catch (_) {{ return; }}
        wl.seen.push(m);
        if (wl.lead !== null && m && m.k === 'join' && m.s === wl.tag) {{
          wl.reply(m.from);
        }}
      }};
    }},
    reply(to) {{
      const f = (text) => wl.post(wl.env({{ k: 'frame', lead: wl.lead, to, text }}));
      wl.post(wl.env({{ k: 'ack', lead: wl.lead, to }}));
      f(wl.hello);
      f(wl.snapshot(7, wl.open));
    }},
    open: [77],
    // The scripted leader: takes the lock if it is free, serves joins with `hello` and a snapshot of `wl.open`.
    async lead(id) {{
      await wl.tagOfSession();
      wl.lead = id;
      const granted = await new Promise((resolve) => {{
        navigator.locks.request(wl.name, {{ ifAvailable: true }}, (lock) => {{
          resolve(lock !== null);
          return lock === null ? undefined : new Promise((r) => {{ wl.release = r; }});
        }});
      }});
      if (granted) {{ wl.listen(id); }}
      return granted;
    }},
    // The scripted follower: joins the group of a leader that is the page's own link.
    async follow(id) {{
      await wl.tagOfSession();
      wl.listen(id);
      wl.post(wl.env({{ k: 'join', from: id }}));
      return wl.name;
    }},
  }};
  window.__wl = wl;
  window.__wlOpens = [];
  const W = window.WebSocket;
  window.WebSocket = new Proxy(W, {{ construct(t, a) {{ window.__wlOpens.push(performance.now()); return Reflect.construct(t, a); }} }});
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

/// Signs in through the real login route, opens Settings (a page with no event link) and installs the scripted participant and
/// the socket counter. The session is the browser's cookie, so a later `GET /api/v1/session` is the same session.
async fn on_settings(f: &Fixture) {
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
    f.open("/settings").await.unwrap();
    f.wait_for(&format!("{READY} === 'settings'"))
        .await
        .unwrap();
    f.page().evaluate(&lib(START_UNIX_MS)).await.unwrap();
}

/// Goes to the Recent page in the page's own navigation (the document stays, and so do the lock and the channel).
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

fn upgrades(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.starts_with(SOCKET))
        .count()
}

fn state(page: &str) -> String {
    format!("{page}?.dataset.live")
}

/// Whether the page shows a card for event `id`.
fn card(id: u64) -> String {
    format!("document.querySelector('.event-card[data-event-id=\"{id}\"]') !== null")
}

/// A condition on the scripted participant's log: a message of kind `k` (and, if given, with `extra`).
fn seen(k: &str, extra: &str) -> String {
    format!("window.__wl.seen.some((m) => m && m.k === {k:?}{extra})")
}

async fn count_seen(f: &Fixture, k: &str) -> u64 {
    eval(
        f,
        &format!("window.__wl.seen.filter((m) => m && m.k === {k:?}).length"),
    )
    .await
    .as_u64()
    .unwrap()
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_follower_page_takes_the_leaders_frames_and_drops_hostile_messages() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            let lead = "1111111111111111";
            assert_eq!(eval(f, &format!("__wl.lead({lead:?})")).await, true, "the scripted leader holds the lock");
            go_recent(f).await;
            f.wait_for(&format!("{} === 'synced'", state(PAGE))).await.unwrap();
            // The page joined the leader, got the leader's replay, and made no upgrade of its own.
            f.wait_for(&card(77)).await.unwrap();
            assert!(count_seen(f, "join").await >= 1, "the page joined");
            assert_eq!(upgrades(f), 0, "a follower makes no upgrade (S2)");
            // Hostile messages, then one valid frame: the valid one shows, the others never do (S3, S6). Each message is
            // sent first, so the valid frame's card proves they were all read before it.
            let tag = eval(f, "__wl.tag").await;
            let tag = tag.as_str().unwrap().to_owned();
            let frame = |v: u64, t: &str, lead: &str, to: Option<&str>, id: u64, seq: u64| {
                let text = format!("{{\"v\":1,\"type\":\"event\",\"seq\":{seq},\"change\":\"opened\",\"event\":{{\"id\":{id},\"camera\":\"cam-sub\",\"kind\":\"person\",\"sources\":[\"onvif\"],\"started_at\":{},\"ended_at\":null,\"end_reason\":null,\"truncated\":false}}}}", START_UNIX_MS - 30_000);
                let mut env = json!({"v": v, "k": "frame", "s": t, "lead": lead, "text": text});
                if let Some(to) = to {
                    env["to"] = json!(to);
                }
                env.to_string()
            };
            let hostile = [
                frame(1, "ffffffffffffffff", lead, None, 90, 8),
                frame(1, &tag, lead, Some("eeeeeeeeeeeeeeee"), 91, 8),
                frame(1, &tag, "dddddddddddddddd", None, 92, 8),
                frame(2, &tag, lead, None, 93, 8),
                "not json at all".to_owned(),
                "x".repeat(60_000),
            ];
            for text in &hostile {
                f.page().evaluate(&format!("__wl.post({text:?})")).await.unwrap();
            }
            f.page().evaluate(&format!("__wl.post({:?})", frame(1, &tag, lead, None, 78, 8))).await.unwrap();
            f.wait_for(&card(78)).await.unwrap();
            for id in [90, 91, 92, 93] {
                assert_eq!(eval(f, &card(id)).await, false, "hostile message for {id} showed");
            }
            // Busy across tabs (S7): the leader's socket closed 1011. The page shows the Busy notice, no login, and rejoins
            // the same leader after its backoff floor, still with no upgrade of its own.
            let joins = count_seen(f, "join").await;
            f.page().evaluate("window.__t = performance.now(); true").await.unwrap();
            f.page()
                .evaluate(&format!("__wl.post(__wl.env({{ k: 'close', lead: {lead:?}, code: 1011 }}))"))
                .await
                .unwrap();
            f.wait_for(&format!("{} === 'busy' && document.getElementById('recent-busy') !== null", state(PAGE)))
                .await
                .unwrap();
            assert_eq!(eval(f, "document.getElementById('login-username') === null").await, true, "not a login prompt");
            f.wait_for(&format!("window.__wl.seen.filter((m) => m && m.k === 'join').length > {joins}"))
                .await
                .unwrap();
            let waited = eval(f, "performance.now() - window.__t").await.as_f64().unwrap();
            assert!(waited >= FLOOR_MS, "a 1011 waits at least the Retry-After floor before it rejoins: {waited} ms");
            f.wait_for(&format!("{} === 'synced' && document.getElementById('recent-busy') === null", state(PAGE)))
                .await
                .unwrap();
            assert_eq!(upgrades(f), 0, "still no upgrade of its own");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_page_takes_over_when_the_leader_goes_and_requeries() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            assert_eq!(eval(f, "__wl.lead('1111111111111111')").await, true);
            go_recent(f).await;
            f.wait_for(&format!("{} === 'synced'", state(PAGE))).await.unwrap();
            f.wait_for(&card(77)).await.unwrap();
            assert_eq!(upgrades(f), 0);
            let lists = "performance.getEntriesByType('resource').filter((e) => e.name.includes('/api/v1/events?')).length";
            // The first load and the first snapshot's requery are both in before the release counts.
            f.wait_for(&format!("{lists} >= 2")).await.unwrap();
            let before = eval(f, lists).await.as_u64().unwrap();
            // The leader's tab goes: the lock is released and no `close` is sent (a crash).
            f.page().evaluate("window.__t = performance.now(); __wl.release(); true").await.unwrap();
            f.wait_for("window.__wlOpens.length >= 1").await.unwrap();
            let gap = eval(f, "window.__wlOpens[0] - window.__t").await.as_f64().unwrap();
            assert!(gap <= TAKEOVER_BOUND_MS, "the takeover's upgrade came {gap} ms after the release");
            f.wait_for(&format!("{} === 'synced'", state(PAGE))).await.unwrap();
            assert_eq!(upgrades(f), 1, "the new leader made exactly one upgrade");
            assert_eq!(eval(f, "window.__wlOpens.length").await, 1);
            // The lock is the page's now, and its connection's snapshot asked for a requery (S9, #603).
            let names = eval(f, "__wl.held()").await;
            assert_eq!(names, json!([eval(f, "__wl.name").await]), "the page holds the group's lock");
            f.wait_for(&format!("{lists} > {before}")).await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_tab_without_web_locks_opens_its_own_socket() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            f.page()
                .evaluate("Object.defineProperty(navigator, 'locks', { value: undefined, configurable: true }); navigator.locks === undefined")
                .await
                .unwrap();
            go_recent(f).await;
            f.wait_for(&format!("{} === 'synced'", state(PAGE))).await.unwrap();
            assert_eq!(upgrades(f), 1, "no Web Locks: the tab's own socket (S11)");
            assert_eq!(eval(f, "window.__wlOpens.length").await, 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_leader_page_serves_a_follower_and_tells_it_when_it_goes() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            on_settings(f).await;
            go_recent(f).await;
            f.wait_for(&format!("{} === 'synced'", state(PAGE))).await.unwrap();
            // The page is the leader: its one upgrade, and the group's lock is held.
            assert_eq!(upgrades(f), 1);
            let held = eval(f, "__wl.held()").await;
            let names = held.as_array().unwrap();
            assert_eq!(names.len(), 1, "exactly one group lock is held: {held}");
            // The scripted follower joins: an ack, then the server's `hello`, then a complete snapshot.
            let follower = "2222222222222222";
            assert_eq!(eval(f, &format!("__wl.follow({follower:?})")).await, names[0]);
            let to_me = format!(" && m.to === {follower:?}");
            f.wait_for(&seen("ack", &to_me)).await.unwrap();
            f.wait_for(&format!(
                "window.__wl.seen.some((m) => m && m.k === 'frame' && m.to === {follower:?} && JSON.parse(m.text).type === 'hello')"
            ))
            .await
            .unwrap();
            f.wait_for(&format!(
                "window.__wl.seen.some((m) => m && m.k === 'frame' && m.to === {follower:?} && JSON.parse(m.text).type === 'snapshot' && JSON.parse(m.text).more === false)"
            ))
            .await
            .unwrap();
            // Garbage and another group's join are ignored (S3): a second, valid join is still answered afterwards.
            let tag = eval(f, "__wl.tag").await;
            let tag = tag.as_str().unwrap().to_owned();
            for junk in [
                "not json".to_owned(),
                "[]".to_owned(),
                json!({"v": 2, "k": "join", "s": tag, "from": "4444444444444444"}).to_string(),
                json!({"v": 1, "k": "join", "s": "ffffffffffffffff", "from": "4444444444444444"}).to_string(),
                json!({"v": 1, "k": "join", "s": tag, "from": "short"}).to_string(),
            ] {
                f.page().evaluate(&format!("__wl.post({junk:?})")).await.unwrap();
            }
            f.page()
                .evaluate("__wl.post(__wl.env({ k: 'join', from: '3333333333333333' }))")
                .await
                .unwrap();
            f.wait_for(&seen("ack", " && m.to === '3333333333333333'")).await.unwrap();
            assert_eq!(eval(f, "window.__wl.seen.some((m) => m && m.k === 'ack' && m.to === '4444444444444444')").await, false);
            // A live event of the server reaches the follower as one frame of the leader, once.
            f.world()
                .open_event(&EventSeed {
                    id: 5,
                    camera: "cam-sub",
                    kind: "person",
                    started_at_ms: START_UNIX_MS - 1_000,
                    ended_at_ms: None,
                })
                .unwrap();
            let live = "window.__wl.seen.filter((m) => m && m.k === 'frame' && m.to === undefined && JSON.parse(m.text).type === 'event' && JSON.parse(m.text).event.id === 5)";
            f.wait_for(&format!("{live}.length === 1")).await.unwrap();
            assert_eq!(upgrades(f), 1, "one upgrade for the group");
            // The page leaves: its link ends, the follower is told, and the lock is free.
            let lead = eval(f, "window.__wl.seen.find((m) => m && m.k === 'ack').lead").await;
            f.page()
                .evaluate("document.querySelector('nav.nav a[href=\"/settings\"]').click()")
                .await
                .unwrap();
            f.wait_for(&seen("close", " && m.code === 1001")).await.unwrap();
            assert_eq!(eval(f, "window.__wl.seen.find((m) => m && m.k === 'close').lead").await, lead, "the leader's own id");
            // A request for the lock is granted only when nobody holds it: the leader released it.
            assert_eq!(
                eval(f, "new Promise((r) => navigator.locks.request(__wl.name, () => r(true)))").await,
                true,
                "the lock is free"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
