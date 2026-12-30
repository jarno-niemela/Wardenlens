//! The Recent page (task #325), through the real Leptos bundle in a real Chrome, the real `wardenlens-api` events list and
//! event socket over the fake world's events (`World::with_event`, `open_event`, `close_event`), the real recordings and clip
//! routes and the fake live hub. Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a condition on the
//! page, and the page's clock is frozen at the world's start (2026-01-15T12:00:00Z), so every range is exact.
//!
//! The world's events (all of `cam-sub` "Front door" unless noted), as minutes before the start:
//! id 1 person 29.5 min before (inside the first recording), id 2 motion on `cam-main` 20 min, id 3 vehicle 9.8 min
//! (inside the second recording), id 4 person 1 min, open. Id 5 is two days old, outside the default range.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventQuery, EventSeed, Fixture, LiveHub, Run, START_UNIX_MS, Session, Theme, World, dist,
    password,
};

const HUB_GUARD: Duration = Duration::from_secs(20);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('recent-page')";
const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;
const T0: i64 = START_UNIX_MS;

fn seed(
    id: u64,
    camera: &'static str,
    kind: &'static str,
    start: i64,
    end: Option<i64>,
) -> EventSeed<'static> {
    EventSeed {
        id,
        camera,
        kind,
        started_at_ms: start,
        ended_at_ms: end,
    }
}

fn base_world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        // Run A: a minute starting 30 minutes before the start; run B: a minute starting 10 minutes before it.
        .with_recordings(
            "cam-sub",
            &[
                Run {
                    ago_ms: 30 * MIN,
                    segments: 30,
                },
                Run {
                    ago_ms: 10 * MIN,
                    segments: 30,
                },
            ],
        )
        .unwrap()
}

fn world() -> World {
    base_world()
        .with_event(&seed(
            1,
            "cam-sub",
            "person",
            T0 - 29 * MIN - 30_000,
            Some(T0 - 29 * MIN),
        ))
        .unwrap()
        .with_event(&seed(
            2,
            "cam-main",
            "motion",
            T0 - 20 * MIN,
            Some(T0 - 20 * MIN + 45_000),
        ))
        .unwrap()
        .with_event(&seed(
            3,
            "cam-sub",
            "vehicle",
            T0 - 10 * MIN + 12_000,
            Some(T0 - 10 * MIN + 12_000 + 3_725),
        ))
        .unwrap()
        .with_event(&seed(4, "cam-sub", "person", T0 - MIN, None))
        .unwrap()
        .with_event(&seed(
            5,
            "cam-sub",
            "motion",
            T0 - 2 * DAY,
            Some(T0 - 2 * DAY + 30_000),
        ))
        .unwrap()
}

async fn start(world: World) -> (Fixture, LiveHub) {
    let hub = LiveHub::new().unwrap();
    let ui = dist::load_default().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    let f = Fixture::start_live(world, ui, live).await.unwrap();
    (f, hub)
}

/// Signs in through the real login route (the browser keeps the cookie).
async fn sign_in(f: &Fixture) {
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
}

/// Opens the Recent page and waits for its first page, its camera names and its event socket's snapshot, and for the one
/// requery that snapshot starts (#603) to have been answered. The requery is the one list request without a `to` (no kind is
/// chosen yet), and the browser records a resource entry when its response is complete, so what follows (`last_query`, the
/// first entry of `event_queries`, the cards) cannot race it. Its merge into the list is a moment after that entry: a test
/// that counts cards waits for the count itself (`settle_first_requery`).
async fn open_recent(f: &Fixture) {
    f.open("/recent").await.unwrap();
    f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
    f.wait_for(&format!(
        "{PAGE}?.dataset.load === 'ready' && {PAGE}?.dataset.live === 'synced'"
    ))
    .await
    .unwrap();
    f.wait_for(
        "performance.getEntriesByType('resource').some((e) => e.name.includes('/events') && !/[?&]to=/.test(e.name))",
    )
    .await
    .unwrap();
}

/// Waits until the first snapshot's requery has been merged into a list of `paged_world`: it counts from 130 s before the
/// newest card (`REQUERY_SLACK_MS`), and the events are 2.15 s apart ([`APART_MS`]), so it adds the events up to the 61st:
/// the list settles at 61 cards, not at the first page's 50. Asserting the count before this holds only while the requery is
/// still in flight.
async fn settle_first_requery(f: &Fixture) {
    f.wait_for(&format!("{PAGE}.dataset.count === '61'"))
        .await
        .unwrap();
}

async fn load_id(page: &Session) -> u64 {
    page.evaluate(&format!("Number({PAGE}.dataset.loadId)"))
        .await
        .unwrap()
        .as_u64()
        .unwrap()
}

/// Sets a select of the filters like a user and waits until the load it starts has answered.
async fn choose(f: &Fixture, select: &str, value: &str) {
    let before = load_id(&f.page()).await;
    f.page()
        .evaluate(&format!(
            "(() => {{ const s = document.getElementById({select:?}); s.value = {value:?}; s.dispatchEvent(new Event('change', {{ bubbles: true }})); return s.value; }})()"
        ))
        .await
        .unwrap();
    f.wait_for(&format!(
        "Number({PAGE}.dataset.loadId) > {before} && {PAGE}.dataset.load === 'ready'"
    ))
    .await
    .unwrap();
}

async fn card_ids(page: &Session) -> Vec<u64> {
    page.evaluate(
        "[...document.querySelectorAll('.event-card')].map((e) => Number(e.dataset.eventId))",
    )
    .await
    .unwrap()
    .as_array()
    .unwrap()
    .iter()
    .map(|v| v.as_u64().unwrap())
    .collect()
}

/// The page's own listing requests (a load's pages, with the range's `to`), not its requeries: since #603 the first snapshot
/// of a load is followed by one requery (from the newest card, no `to` unless a kind is chosen), whichever of it and the
/// first page comes first, and what these tests count is the pages the page asked for.
fn list_queries(f: &Fixture) -> Vec<EventQuery> {
    f.world()
        .event_queries()
        .into_iter()
        .filter(|q| q.to.is_some())
        .collect()
}

fn last_query(f: &Fixture) -> EventQuery {
    f.world().event_queries().pop().expect("a list request")
}

/// The second half of criterion 1: each change of a filter is one request with the matching parameters, and the list follows.
async fn filters_issue_the_matching_queries(f: &Fixture) {
    let text = |s: &str| Some(s.to_owned());
    let page = f.page();
    // A camera: the same range, that camera only.
    choose(f, "recent-camera", "cam-main").await;
    assert_eq!(
        last_query(f),
        EventQuery {
            camera: text("cam-main"),
            from: text("2026-01-14T12:00:00.000Z"),
            to: text("2026-01-15T12:00:00.000Z"),
            limit: text("50"),
            ..EventQuery::default()
        }
    );
    assert_eq!(card_ids(&page).await, [2]);
    // A kind (the camera back to all): both bounds, seven days at most.
    choose(f, "recent-camera", "").await;
    choose(f, "recent-kind", "person").await;
    assert_eq!(
        last_query(f),
        EventQuery {
            kind: text("person"),
            from: text("2026-01-14T12:00:00.000Z"),
            to: text("2026-01-15T12:00:00.000Z"),
            limit: text("50"),
            ..EventQuery::default()
        }
    );
    assert_eq!(card_ids(&page).await, [4, 1]);
    // "Any time" is not offered while a kind is chosen.
    assert_eq!(
        page.evaluate("document.querySelector('#recent-range option[value=\"any\"]').disabled")
            .await
            .unwrap(),
        true
    );
    // Seven days with the kind: both bounds, exactly seven days apart; the old event is a motion, so not a person.
    choose(f, "recent-range", "7d").await;
    let q = last_query(f);
    assert_eq!(
        (q.kind.as_deref(), q.from.as_deref(), q.to.as_deref()),
        (
            Some("person"),
            Some("2026-01-08T12:00:00.000Z"),
            Some("2026-01-15T12:00:00.000Z")
        )
    );
    // Without the kind, any time: no bounds at all, and the old event is listed.
    choose(f, "recent-kind", "").await;
    choose(f, "recent-range", "any").await;
    assert_eq!(
        last_query(f),
        EventQuery {
            limit: text("50"),
            ..EventQuery::default()
        }
    );
    assert_eq!(card_ids(&page).await, [4, 3, 2, 1, 5]);
    // Choosing a kind from "any time" narrows the range to the last 24 hours rather than send a refused request.
    choose(f, "recent-kind", "motion").await;
    assert_eq!(
        page.evaluate("document.getElementById('recent-range').value")
            .await
            .unwrap(),
        "24h"
    );
    // The rule over everything the page asked for: a kind always had both bounds, at most seven days apart.
    for q in f.world().event_queries() {
        if q.kind.is_some() {
            let (from, to) = (q.from.as_deref().unwrap(), q.to.as_deref().unwrap());
            let ms = |t: &str| wardenlens_e2e::parse_utc_ms(t).unwrap();
            assert!(ms(to) - ms(from) <= 7 * DAY, "{q:?}");
        }
    }
}

/// Criterion 1: the fake events render newest first, as text; changing a filter issues the matching query on the fake API.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn events_render_newest_first_and_a_filter_change_issues_the_matching_query() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_recent(f).await;
            let page = f.page();
            let text = |s: &str| Some(s.to_owned());
            // Newest first; the two-day-old event is outside the default range (the last 24 hours).
            assert_eq!(card_ids(&page).await, [4, 3, 2, 1]);
            // The first request: no camera, no kind, the last 24 hours before the frozen clock, one page of 50.
            assert_eq!(
                f.world().event_queries()[0],
                EventQuery {
                    from: text("2026-01-14T12:00:00.000Z"),
                    to: text("2026-01-15T12:00:00.000Z"),
                    limit: text("50"),
                    ..EventQuery::default()
                }
            );
            // What a card shows: the camera's name, the kind, the start in UTC, the duration; "ongoing" while open.
            let card = |id: u64, part: &str| {
                format!("document.querySelector('.event-card[data-event-id=\"{id}\"] .event-{part}').textContent")
            };
            assert_eq!(page.evaluate(&card(4, "camera")).await.unwrap(), "Front door");
            assert_eq!(page.evaluate(&card(4, "kind")).await.unwrap(), "Person");
            assert_eq!(page.evaluate(&card(4, "start")).await.unwrap(), "2026-01-15 11:59:00 UTC");
            assert_eq!(page.evaluate(&card(4, "duration")).await.unwrap(), "ongoing");
            assert_eq!(page.evaluate(&card(2, "camera")).await.unwrap(), "Garage");
            assert_eq!(page.evaluate(&card(2, "duration")).await.unwrap(), "45 s");
            assert_eq!(page.evaluate(&card(3, "duration")).await.unwrap(), "3 s");
            // Text only: a card holds the link, the thumbnail placeholder and four spans, nothing else.
            let tags = page
                .evaluate("[...new Set([...document.querySelectorAll('.event-card *')].map((e) => e.tagName))].sort()")
                .await
                .unwrap();
            assert_eq!(tags, json!(["A", "SPAN"]));

            filters_issue_the_matching_queries(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 2: an `opened` message inserts a card at the top without a reload, a `closed` one updates it in place, and an
/// event the filter does not select is not inserted.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_live_event_is_inserted_at_the_top_without_a_reload_and_updated_when_it_closes() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_recent(f).await;
            let page = f.page();
            page.evaluate("window.__same_page = 'yes'").await.unwrap();
            let lists_before = list_queries(f).len();
            f.world().open_event(&seed(10, "cam-main", "animal", T0 - 500, None)).unwrap();
            f.wait_for("document.querySelector('.event-card')?.dataset.eventId === '10'").await.unwrap();
            assert_eq!(card_ids(&page).await, [10, 4, 3, 2, 1]);
            assert_eq!(page.evaluate("window.__same_page").await.unwrap(), "yes", "no reload");
            assert_eq!(list_queries(f).len(), lists_before, "inserted from the socket, not by listing again");
            assert_eq!(
                page.evaluate("document.querySelector('.event-card[data-event-id=\"10\"]').dataset.state").await.unwrap(),
                "open"
            );
            assert_eq!(
                page.evaluate("document.querySelector('.event-card[data-event-id=\"10\"] .event-duration').textContent").await.unwrap(),
                "ongoing"
            );
            // It closes: the same card, ended, with its length.
            f.world().close_event(10, T0 - 500 + 7_000).unwrap();
            f.wait_for("document.querySelector('.event-card[data-event-id=\"10\"]')?.dataset.state === 'closed'").await.unwrap();
            assert_eq!(
                page.evaluate("document.querySelector('.event-card[data-event-id=\"10\"] .event-duration').textContent").await.unwrap(),
                "7 s"
            );
            assert_eq!(card_ids(&page).await, [10, 4, 3, 2, 1], "one card per event");

            // A filter: events of other cameras do not appear. The non-matching one is sent first; messages arrive in order, so
            // when the matching one is there the other has been handled.
            choose(f, "recent-camera", "cam-sub").await;
            f.world().open_event(&seed(11, "cam-main", "person", T0 - 300, None)).unwrap();
            f.world().open_event(&seed(12, "cam-sub", "person", T0 - 200, None)).unwrap();
            f.wait_for("document.querySelector('.event-card')?.dataset.eventId === '12'").await.unwrap();
            assert_eq!(card_ids(&page).await, [12, 4, 3, 1]);
            // The same for a kind.
            choose(f, "recent-kind", "vehicle").await;
            f.world().open_event(&seed(13, "cam-sub", "motion", T0 - 100, None)).unwrap();
            f.world().open_event(&seed(14, "cam-sub", "vehicle", T0 - 50, None)).unwrap();
            f.wait_for("document.querySelector('.event-card')?.dataset.eventId === '14'").await.unwrap();
            assert_eq!(card_ids(&page).await, [14, 3]);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// How many times the page asked for the event socket so far (each upgrade request is logged).
fn socket_attempts(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.starts_with("/api/v1/events/ws"))
        .count()
}

/// #604, ADR 0007 section 9: a socket the server closes with `1001` (shutdown) is reopened after a backoff, again and again (the
/// real signal stays fired, so each new socket is closed too), and the page stays on screen with its list. The wait is on the
/// count of upgrade requests the server logged, never on time; the delays are the page's own jittered backoff, which grows.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_socket_closed_1001_is_reopened_after_a_backoff() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_recent(f).await;
            let before = socket_attempts(f);
            assert_eq!(before, 1, "one socket for the page");
            f.world().stop_event_sockets();
            // Two reconnects: the first after about a second, the second after about two.
            f.world()
                .wait_for_requests("/api/v1/events/ws", before + 2)
                .await;
            assert_eq!(
                f.page()
                    .evaluate(&format!("{PAGE}.dataset.count"))
                    .await
                    .unwrap(),
                "4",
                "the list stays"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A condition that is true once the `<video>` has been at `readyState >= 2` and its `currentTime` has advanced **by
/// playing** (`playback_309::plays`).
fn plays(selector: &str) -> String {
    format!(
        r"(() => {{
  const v = document.querySelector({selector:?});
  if (!v) return false;
  const all = (window.__plays ??= {{}});
  const st = (all[{selector:?}] ??= {{ last: null, advanced: false, maxReady: 0, hooked: false }});
  if (!st.hooked) {{
    st.hooked = true;
    v.addEventListener('seeking', () => {{ st.last = null; }});
    v.addEventListener('seeked', () => {{ st.last = null; }});
  }}
  st.maxReady = Math.max(st.maxReady, v.readyState);
  if (v.readyState >= 2 && !v.seeking && !v.paused) {{
    if (st.last === null) st.last = v.currentTime;
    else if (v.currentTime > st.last + 0.02) st.advanced = true;
  }}
  return st.maxReady >= 2 && st.advanced;
}})()"
    )
}

/// Criterion 3: a click on a card plays its clip from the event's start minus two seconds: the full-screen view opens in
/// recorded mode at that time, the clip route is asked for it, and the video plays.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn clicking_a_card_plays_the_clip_from_two_seconds_before_the_start() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_recent(f).await;
            let page = f.page();
            f.set_view(1280, Theme::Light).await.unwrap();
            let start = T0 - 29 * MIN - 30_000;
            let want = start - 2_000;
            assert_eq!(
                page.evaluate("document.querySelector('.event-card[data-event-id=\"1\"] a.event-link').getAttribute('href')").await.unwrap(),
                format!("/live/cam-sub?t={want}")
            );
            assert!(f.world().clip_requests().is_empty(), "no clip before the click");
            click(&page, f.browser().layers(), ".event-card[data-event-id=\"1\"] a.event-link").await;
            f.wait_for(&format!("location.pathname === '/live/cam-sub' && location.search === '?t={want}'")).await.unwrap();
            f.wait_for("document.querySelector('#live-full')?.dataset.view === 'recorded'").await.unwrap();
            hub.wait_until("the live stream is closed for the recording", HUB_GUARD, |s| s.open == 0).await.unwrap();
            page.evaluate("window.__plays = {}").await.unwrap();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            let asked = f.world().clip_requests();
            assert_eq!(asked.len(), 1, "{asked:?}");
            assert_eq!((asked[0].camera.as_str(), asked[0].from_ms, asked[0].download), ("cam-sub", want, false));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Between the starts of two events of [`paged_world`], each half a second long: 61 of them end within the requery's 130 s.
const APART_MS: i64 = 2_150;

fn paged_world(count: u64) -> World {
    let mut world = base_world().with_events();
    for i in 0..count {
        let start = T0 - APART_MS * i64::try_from(i + 1).unwrap();
        let kind = ["motion", "person", "vehicle"][usize::try_from(i % 3).unwrap()];
        world = world
            .with_event(&seed(i + 1, "cam-sub", kind, start, Some(start + 500)))
            .unwrap();
    }
    world
}

async fn count(page: &Session) -> u64 {
    page.evaluate(&format!("Number({PAGE}.dataset.count)"))
        .await
        .unwrap()
        .as_u64()
        .unwrap()
}

/// Infinite scroll: the next page is read by cursor with the same filter when the end of the list comes into view, and by the
/// "Load more" button; no card repeats, even when a live event shifts the list between two pages.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn scrolling_to_the_end_reads_the_next_page_by_cursor_and_no_card_repeats() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(paged_world(120)).await;
        f.run(async |f| {
            sign_in(f).await;
            f.set_view(1280, Theme::Light).await.unwrap();
            open_recent(f).await;
            let page = f.page();
            settle_first_requery(f).await;
            assert_eq!(count(&page).await, 61, "the first page of fifty and the requery's eleven more");
            assert_eq!(list_queries(f).len(), 1, "one page asked for");
            // The button is there while pages remain, and it is the way when the end is not in view: it reads page two.
            // Two clicks in one task: the second finds the page already on its way and asks for nothing.
            page.evaluate("(() => { const b = document.getElementById('recent-more'); b.click(); b.click(); return true; })()")
                .await
                .unwrap();
            f.wait_for(&format!(
                "{PAGE}.dataset.pages === '2' && {PAGE}.dataset.count === '100' && {PAGE}.dataset.load === 'ready'"
            ))
            .await
            .unwrap();
            assert_eq!(list_queries(f).len(), 2, "one request for page two, not two");
            // A live event shifts the list by one before the last page: the page that follows repeats the oldest card of the
            // one before, and the page shows it once.
            f.world()
                .open_event(&seed(500, "cam-sub", "person", T0 - 10, None))
                .unwrap();
            f.wait_for(&format!("{PAGE}.dataset.count === '101'"))
                .await
                .unwrap();
            // Scrolling the end of the list into view reads the last page without a click.
            page.evaluate("document.getElementById('recent-sentinel').scrollIntoView()")
                .await
                .unwrap();
            f.wait_for(&format!(
                "{PAGE}.dataset.pages === '3' && {PAGE}.dataset.load === 'ready'"
            ))
            .await
            .unwrap();
            f.wait_for("document.getElementById('recent-more').hidden")
                .await
                .unwrap();
            assert_eq!(count(&page).await, 121);
            let ids = card_ids(&page).await;
            assert_eq!(
                ids.iter().collect::<BTreeSet<_>>().len(),
                ids.len(),
                "no card twice"
            );
            assert_eq!(ids.first(), Some(&500), "newest first");
            // The queries: one filter, one window, the cursor of the page before on each later page.
            let queries = list_queries(f);
            assert_eq!(queries.len(), 3, "{queries:?}");
            assert_eq!(queries[0].cursor, None);
            for (i, q) in queries.iter().enumerate().skip(1) {
                assert!(q.cursor.is_some(), "page {} has a cursor", i + 1);
                assert_eq!(
                    (&q.camera, &q.kind, &q.from, &q.to, &q.limit),
                    (
                        &queries[0].camera,
                        &queries[0].kind,
                        &queries[0].from,
                        &queries[0].to,
                        &queries[0].limit
                    )
                );
            }
            assert_ne!(queries[1].cursor, queries[2].cursor);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The cap: at most ten pages are loaded, then the list says it was cut and offers no more.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn at_most_ten_pages_are_loaded_and_the_list_says_it_was_cut() {
    tokio::time::timeout(GUARD + Duration::from_secs(60), async {
        let (f, _hub) = start(paged_world(520)).await;
        f.run(async |f| {
            sign_in(f).await;
            f.set_view(1280, Theme::Light).await.unwrap();
            open_recent(f).await;
            settle_first_requery(f).await;
            let page = f.page();
            for pages in 2..=10 {
                page.evaluate("document.getElementById('recent-more').click()").await.unwrap();
                f.wait_for(&format!("{PAGE}.dataset.pages === '{pages}' && {PAGE}.dataset.load === 'ready'")).await.unwrap();
            }
            f.wait_for("document.getElementById('recent-more').hidden && !document.getElementById('recent-cut').hidden").await.unwrap();
            assert_eq!(count(&page).await, 500);
            assert_eq!(list_queries(f).len(), 10);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A failed list shows its notice and a way to try again, and the page is still ready (a rendered answer).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_world_without_events_shows_the_failure_and_still_settles() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(base_world()).await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/recent").await.unwrap();
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            assert_eq!(
                f.page()
                    .evaluate("document.getElementById('recent-notice').dataset.notice")
                    .await
                    .unwrap(),
                "error"
            );
            assert_eq!(
                f.page()
                    .evaluate("!!document.getElementById('recent-retry')")
                    .await
                    .unwrap(),
                true
            );
            assert_eq!(
                f.page()
                    .evaluate("document.querySelectorAll('.event-card').length")
                    .await
                    .unwrap(),
                0
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 4: the page at 360, 768, 1280, 1920 and 2560 px, light and dark, each compared with its committed baseline
/// (`recent.<width>.<theme>`, ADR 0011 sections 6 and 7). `WARDENLENS_BLESS=1` writes a baseline whose comparison failed
/// (refused in CI).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_recent_page_shots_at_every_width_and_theme() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            open_recent(f).await;
            let baselines = f.baselines().unwrap();
            f.matrix("recent", &baselines, async |f, width, _theme| {
                // Read from the DOM so a baseline blessed with the wrong layout cannot pass quietly: no sideways overflow,
                // the filters and every card inside the window, one card per event, the cards as wide as their column.
                let layout = f
                    .page()
                    .evaluate(&format!(
                        "(() => {{ const w = innerWidth; const inside = (e) => {{ const r = e.getBoundingClientRect(); return r.left >= -0.5 && r.right <= w + 0.5; }}; const cards = [...document.querySelectorAll('.event-card')]; return {{ width: w === {width}, overflow: document.documentElement.scrollWidth <= w, filters: [...document.querySelectorAll('#recent-filters select')].every(inside), cards: cards.length === 4 && cards.every(inside), order: cards.map((c) => c.dataset.eventId).join() === '4,3,2,1', tall: cards.every((c) => c.getBoundingClientRect().height >= 60) }}; }})()"
                    ))
                    .await?;
                assert_eq!(
                    layout,
                    json!({ "width": true, "overflow": true, "filters": true, "cards": true, "order": true, "tall": true }),
                    "the Recent page at {width} px"
                );
                Ok(())
            })
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
