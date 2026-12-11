//! #631 (ADR 0007 section 9, W2b form B): the event socket's `1011` shows the Busy notice, through the real Leptos bundle in a
//! real Chrome and the real `wardenlens-api` event socket. The server closes a socket `1011` at the third failed re-validation
//! period in a row (a store error, not a revoke). `World::fail_session_revalidation` makes the re-validation's own session
//! lookup fail while every request's lookup works, so the page stays signed in and only the socket's close is under test.
//! The server's period is tokio's real 30 s timer (`World::advance` moves the fake clock, not tokio's), so each row takes 90 to
//! 95 s of real time; nothing sleeps: every wait is a condition on the page, under a hang guard.
//!
//! Rows (Live `#live-busy`, Recent `#recent-busy`): the notice is absent while the socket is healthy; after the `1011` it
//! shows (the page's link state is `busy`) and the page does **not** show the login prompt (a `1011` is not a revoke); the link
//! reconnects after its backoff (never sooner than the server's `Retry-After` floor, 5 s) and the first snapshot of the new
//! socket clears the notice.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, LiveHub, START_UNIX_MS, World, dist, password};

/// The hang guard: the `1011` takes 90 to 95 s of real time.
const GUARD: Duration = Duration::from_secs(170);
/// How long the wait for the `1011` may take (90 to 95 s after the socket opened).
const BUSY_WAIT: Duration = Duration::from_secs(120);
/// How long the wait for the reconnect may take: the backoff is the `Retry-After` floor, 5 to 7.5 s.
const RECONNECT_WAIT: Duration = Duration::from_secs(40);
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

/// Signs in through the real route from the page's own origin and opens `page` with its socket synced.
async fn open(f: &Fixture, page: Page) {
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
    f.open(page.path()).await.unwrap();
    f.wait_for(&format!("{READY} === {:?}", page.ready()))
        .await
        .unwrap();
    f.wait_for(&format!("{} === 'synced'", page.state()))
        .await
        .unwrap();
}

/// The socket closes `1011` (three failed re-validations): the notice shows, the page stays signed in, and the reconnect's
/// snapshot clears it.
async fn a_1011_shows_the_notice_and_the_next_snapshot_clears_it(page: Page) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(page), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            open(f, page).await;
            assert_eq!(sockets(f), 1, "one socket");
            f.wait_for(&format!("!({})", page.notice_shown()))
                .await
                .unwrap();
            f.world().fail_session_revalidation(true);

            // The third failed period closes the socket 1011: the page says busy and shows the notice.
            f.page()
                .wait_for_within(
                    &format!("{} === 'busy' && {}", page.state(), page.notice_shown()),
                    BUSY_WAIT,
                )
                .await
                .unwrap();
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

            // The link reconnects after its backoff; the new socket's snapshot clears the notice.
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
                .unwrap();
            assert!(sockets(f) >= 2, "a second socket was opened");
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
        })
        .await
        .unwrap();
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
