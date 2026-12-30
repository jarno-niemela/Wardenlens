//! #653 (ADR 0007 W2b): a `4401` on the page's event socket, through the real Leptos bundle in a real Chrome and the real
//! `wardenlens-api` event socket. The close comes from the server itself: the event socket re-validates its credential every
//! 30 s (`revalidation::watch`, a tokio interval on the real clock), so these rows end the session in the fake store
//! (`World::end_sessions`, or the login that replaces the page's session) and wait **on the page** for what the revoke does.
//! `World::advance` cannot drive that timer (it moves the fake clock the router reads, not tokio's), so each row takes up to
//! 30 s of real time; nothing sleeps: every wait is a condition on the page or on the request log, under a hang guard.
//!
//! Rows: a `4401` under the page's current session on Live (a) and on Recent (b) shows the login prompt at `/login?next=...`
//! and a login returns to the page; after a same-user CSRF refresh (a second login from the page replaces its session, a
//! logout with the old token is answered `403`, and the page takes the new token) a `4401` on the socket opened under the old
//! token re-checks the session (c): an ended one shows the login, a valid one reconnects the socket and keeps the page signed
//! in.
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
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, START_GUARD, START_UNIX_MS, Session, World, dist, password,
};

/// The hang guard: the server's re-validation period is 30 s of real time, so the guard of the other rows is too short.
const GUARD: Duration = START_GUARD.saturating_add(Duration::from_secs(150));
/// How long a wait for the server's re-validation may take: its period is 30 s.
const REVOKE_WAIT: Duration = Duration::from_secs(50);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
/// The upgrade requests of the event socket, as the request log spells them.
const SOCKET: &str = "/api/v1/events/ws";

#[derive(Clone, Copy)]
enum Page {
    Live,
    Recent,
}

impl Page {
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

    /// A condition that is true while the page's event socket has delivered its snapshot.
    const fn synced(self) -> &'static str {
        match self {
            Self::Live => "document.getElementById('live-page')?.dataset.motionFeed === 'synced'",
            Self::Recent => "document.getElementById('recent-page')?.dataset.live === 'synced'",
        }
    }
}

/// The world of `page`. Live has no camera: a tile would play video and ask for a recap, and a call of the page answered `401`
/// after the session ended would end the session before the server's `4401` arrives; the row is about the socket's close.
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

async fn start(page: Page) -> (Fixture, LiveHub) {
    let hub = LiveHub::new().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    let f = Fixture::start_live(world(page), dist::load_default().unwrap(), live)
        .await
        .unwrap();
    (f, hub)
}

/// A login through the real route from the page's own origin; the browser keeps the cookie.
async fn login_by_fetch(f: &Fixture) {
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

/// Signs in and opens `page`, waiting for its event socket's snapshot.
async fn open(f: &Fixture, page: Page) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    login_by_fetch(f).await;
    f.open(page.path()).await.unwrap();
    f.wait_for(&format!("{READY} === {:?}", page.ready()))
        .await
        .unwrap();
    f.wait_for(page.synced()).await.unwrap();
    if matches!(page, Page::Recent) {
        // The first load and the requery the snapshot starts (#603) are answered: a call of the page that is still in flight
        // when the session ends would end it with its own `401`, before the socket's `4401`. The requery is the one list
        // request without a `to`; the browser records a resource entry when a response is complete.
        f.wait_for(
            "document.getElementById('recent-page')?.dataset.load === 'ready' && performance.getEntriesByType('resource').some((e) => e.name.includes('/events') && !/[?&]to=/.test(e.name))",
        )
        .await
        .unwrap();
    }
    if matches!(page, Page::Live) {
        // Live polls its camera list every 10 s on a real timer, and that call's own `401` would end the session before the
        // server's 30 s `4401`: stop the page's intervals (its poll and its clock tick), so that only the socket can tell.
        f.page()
            .evaluate(
                "(() => { for (let i = 0; i < 100000; i++) clearInterval(i); return true; })()",
            )
            .await
            .unwrap();
    }
}

async fn location(page: &Session) -> String {
    page.evaluate("location.pathname + location.search")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// Waits for the login prompt that remembers `page`, signs in through its form and waits for `page` again.
async fn login_prompt_then_back(f: &Fixture, page: Page) {
    f.page()
        .wait_for_within(&format!("{READY} === 'login'"), REVOKE_WAIT)
        .await
        .unwrap();
    let next = format!("/login?next=%2F{}", page.ready());
    assert_eq!(
        location(&f.page()).await,
        next,
        "the prompt remembers the page"
    );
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
    assert_eq!(
        location(&f.page()).await,
        page.path(),
        "a login returns to the page"
    );
}

/// A `4401` under the page's current session: the session ends and the login prompt shows; a login returns to the page.
async fn revoked_under_the_current_session(page: Page) {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(page).await;
        f.run(async |f| {
            open(f, page).await;
            assert_eq!(f.world().end_sessions(), 1);
            login_prompt_then_back(f, page).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Gives the page a second session of the same user and a refreshed token, with its event socket still open under the old
/// session and token: a login from the page replaces the session its cookie carried, and a logout with the old token is
/// answered `403` (the page shows the error and takes the new token).
async fn refresh_the_token(f: &Fixture) {
    login_by_fetch(f).await;
    click(&f.page(), f.browser().layers(), "#logout-button").await;
    f.wait_for("document.getElementById('logout-error') !== null")
        .await
        .unwrap();
}

/// After a CSRF refresh, a `4401` on the old socket re-checks the session; `ended` says whether the session is gone by then.
async fn revoked_after_a_refresh(page: Page, ended: bool) {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(page).await;
        f.run(async |f| {
            open(f, page).await;
            refresh_the_token(f).await;
            let sockets = f
                .world()
                .requests()
                .iter()
                .filter(|r| r.starts_with(SOCKET))
                .count();
            assert_eq!(sockets, 1, "one socket, opened under the old session");
            if ended {
                assert_eq!(f.world().end_sessions(), 1, "the new session");
                login_prompt_then_back(f, page).await;
            } else {
                // The server revokes the old session at its next check; the new one is valid, so the re-check says so and the
                // page opens a second socket under the new token.
                f.world().wait_for_requests(SOCKET, 2).await;
                f.page()
                    .wait_for_within(page.synced(), REVOKE_WAIT)
                    .await
                    .unwrap();
                assert_eq!(location(&f.page()).await, page.path(), "still signed in");
                assert_eq!(f.world().session_count(), 1);
            }
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_4401_under_the_current_session_on_live_shows_the_login_and_a_login_returns() {
    revoked_under_the_current_session(Page::Live).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_4401_under_the_current_session_on_recent_shows_the_login_and_a_login_returns() {
    revoked_under_the_current_session(Page::Recent).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_refresh_a_4401_on_the_old_socket_of_live_with_the_session_ended_shows_the_login() {
    revoked_after_a_refresh(Page::Live, true).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_refresh_a_4401_on_the_old_socket_of_recent_with_the_session_ended_shows_the_login()
{
    revoked_after_a_refresh(Page::Recent, true).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_refresh_a_4401_on_the_old_socket_of_live_with_a_valid_session_reconnects() {
    revoked_after_a_refresh(Page::Live, false).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_refresh_a_4401_on_the_old_socket_of_recent_with_a_valid_session_reconnects() {
    revoked_after_a_refresh(Page::Recent, false).await;
}
