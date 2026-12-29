//! False alarms on the Recent page (task #823, ADR 0017 section 7), through the real bundle in a real Chrome and the real
//! `wardenlens-api` events list and socket over the fake world's events. Synthetic data, loopback only, no sleeps: every wait is
//! a condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::events::{FilterReason, Verdict};
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, LiveHub, START_UNIX_MS, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('recent-page')";
const SWITCH: &str = "document.getElementById('recent-show-filtered')";
const IDS: &str =
    "[...document.querySelectorAll('.event-card')].map((e) => e.dataset.eventId).join()";
const MIN: i64 = 60_000;
const T0: i64 = START_UNIX_MS;

fn motion(id: u64, start: i64, end: Option<i64>) -> EventSeed<'static> {
    EventSeed {
        id,
        camera: "cam-1",
        kind: "motion",
        started_at_ms: start,
        ended_at_ms: end,
    }
}

/// How many list requests without an end the page has made: only a requery has none.
const REQUERIES: &str = "performance.getEntriesByType('resource').filter((e) => e.name.includes('/events?') && !/[?&]to=/.test(e.name)).length";
const CARD_6: &str = "document.querySelector('.event-card[data-event-id=\"6\"]')";

/// Events 1 to 5, a minute apart: 1 not judged, 2 to 4 false alarms of each reason, 5 real.
fn world() -> World {
    let mut world = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-1", "Garden")
        .unwrap();
    let verdicts = [
        Verdict::None,
        Verdict::Filtered(FilterReason::UsualMotion),
        Verdict::Filtered(FilterReason::Streak),
        Verdict::Filtered(FilterReason::LightChange),
        Verdict::Real,
    ];
    for (id, verdict) in (1_u64..).zip(verdicts) {
        let start = T0 - (10 - i64::try_from(id).unwrap()) * MIN;
        world = world
            .with_judged_event(&motion(id, start, Some(start + 9_000)), verdict)
            .unwrap();
    }
    world
}

/// Runs `body` on the Recent page of a signed-in viewer, once the page is ready and its socket synced.
async fn on_recent(world: World, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let ui = dist::load_default().unwrap();
        let f = Fixture::start_live(world, ui, live).await.unwrap();
        f.run(async |f| {
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            let login = json!({ "username": "viewer-1", "password": password() }).to_string();
            let status = f
                .page()
                .evaluate_awaited(&format!(
                    "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
                ))
                .await
                .unwrap();
            assert_eq!(status, 200, "the login");
            f.set_view(360, Theme::Light).await.unwrap();
            f.open("/recent").await.unwrap();
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            f.wait_for(&format!(
                "{PAGE}.dataset.load === 'ready' && {PAGE}.dataset.live === 'synced'"
            ))
            .await
            .unwrap();
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

async fn shows(f: &Fixture, ids: &str) {
    f.wait_for(&format!("{IDS} === {ids:?}")).await.unwrap();
}

async fn space(f: &Fixture) {
    for kind in ["keyDown", "keyUp"] {
        let mut key =
            json!({ "type": kind, "key": " ", "code": "Space", "windowsVirtualKeyCode": 32 });
        if kind == "keyDown" {
            key["text"] = json!(" ");
        }
        f.page().send("Input.dispatchKeyEvent", key).await.unwrap();
    }
}

/// The role, the name and the state of the switch, as a screen reader gets them.
async fn switch_as_heard(f: &Fixture) -> (String, String, String) {
    let page = f.page();
    let tree = page
        .send("Accessibility.getFullAXTree", json!({}))
        .await
        .unwrap();
    let found: Vec<_> = tree["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["role"]["value"] == "switch")
        .collect();
    assert_eq!(found.len(), 1, "one switch: {found:?}");
    let node = found[0];
    let checked = node["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "checked")
        .unwrap();
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    (
        text(&node["role"]["value"]),
        text(&node["name"]["value"]),
        text(&checked["value"]["value"]),
    )
}

/// The switch works with the keyboard alone and says what it is; the marks are words; it is off again on the next visit.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_switch_shows_the_filtered_events_with_their_reason_in_words() {
    on_recent(world(), async |f| {
        let page = f.page();
        let heard = |state: &str| {
            (
                "switch".to_owned(),
                "Show filtered".to_owned(),
                state.to_owned(),
            )
        };
        shows(f, "5,1").await;
        assert_eq!(switch_as_heard(f).await, heard("false"));
        assert!(
            f.world().event_queries().iter().any(|q| q.to.is_some() && q.show.is_none()),
            "the list as every client gets it"
        );

        page.evaluate(&format!("{SWITCH}.focus()")).await.unwrap();
        space(f).await;
        shows(f, "5,4,3,2,1").await;
        assert_eq!(switch_as_heard(f).await, heard("true"));
        assert_eq!(
            page.evaluate(&format!("document.activeElement === {SWITCH}"))
                .await
                .unwrap(),
            true,
            "the focus stays"
        );
        let marks = page
            .evaluate("[...document.querySelectorAll('.event-card')].map((e) => e.querySelector('.event-mark')?.textContent ?? '')")
            .await
            .unwrap();
        assert_eq!(
            marks,
            json!([
                "",
                "Filtered: only the light changed",
                "Filtered: probably an insect or rain close to the camera",
                "Filtered: movement that is usual here",
                ""
            ])
        );
        let inside = page
            .evaluate("document.documentElement.scrollWidth <= innerWidth && document.querySelector('.recent-switch').getBoundingClientRect().height >= 44")
            .await
            .unwrap();
        assert_eq!(inside, true, "fits a phone, and is big enough to press");

        space(f).await;
        shows(f, "5,1").await;
        assert_eq!(switch_as_heard(f).await, heard("false"));
        space(f).await;
        shows(f, "5,4,3,2,1").await;
        f.open("/recent").await.unwrap();
        f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
        shows(f, "5,1").await;
    })
    .await;
}

/// A live event waits for its verdict, then says "checking"; it leaves when it is filtered and comes back at its place, open or
/// closed, without a reload.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_live_event_leaves_and_comes_back_with_its_verdict_without_a_reload() {
    on_recent(world(), async |f| {
        let page = f.page();
        let streak = Verdict::Filtered(FilterReason::Streak);
        page.evaluate("window.__same_page = 'yes'").await.unwrap();
        shows(f, "5,1").await;
        let mark = |id: u64| {
            format!("document.querySelector('.event-card[data-event-id=\"{id}\"] .event-mark')?.textContent ?? null")
        };

        // Not judged in time: it appears, being checked.
        f.world().open_judged_event(&motion(6, T0 - 3_000, None), Verdict::Pending).unwrap();
        shows(f, "6,5,1").await;
        assert_eq!(page.evaluate(&mark(6)).await.unwrap(), "checking");
        f.world().judge_event(6, streak).unwrap();
        shows(f, "5,1").await;
        // A newer one, so the place is visible; then doubt, after the close.
        f.world().open_event(&motion(7, T0 - 1_000, None)).unwrap();
        shows(f, "7,5,1").await;
        f.world().close_event(6, T0 - 500).unwrap();
        f.world().judge_event(6, Verdict::None).unwrap();
        shows(f, "7,6,5,1").await;
        assert_eq!(page.evaluate(&mark(6)).await.unwrap(), json!(null));

        // Judged at once: never drawn. The messages come in order, so when 9 is there 8 has been handled.
        page.evaluate("(() => { window.__drawn = []; new MutationObserver((all) => { for (const m of all) for (const n of m.addedNodes) if (n.dataset?.eventId) window.__drawn.push(n.dataset.eventId); }).observe(document.getElementById('recent-list'), { childList: true, subtree: true }); return true; })()").await.unwrap();
        f.world().open_judged_event(&motion(8, T0 - 400, None), Verdict::Pending).unwrap();
        f.world().judge_event(8, streak).unwrap();
        f.world().open_event(&motion(9, T0 - 300, None)).unwrap();
        shows(f, "9,7,6,5,1").await;
        assert_eq!(page.evaluate("window.__drawn.join()").await.unwrap(), "9");

        // A card that changes keeps the keyboard focus: what is said about the event changes, the card stays.
        f.world().open_judged_event(&motion(10, T0 - 200, None), Verdict::Pending).unwrap();
        shows(f, "10,9,7,6,5,1").await;
        let text = |part: &str| {
            format!("document.querySelector('.event-card[data-event-id=\"10\"] .event-{part}')?.textContent ?? null")
        };
        assert_eq!(page.evaluate(&text("mark")).await.unwrap(), "checking");
        page.evaluate("document.querySelector('.event-card[data-event-id=\"10\"] a').focus()").await.unwrap();
        f.world().judge_event(10, Verdict::Real).unwrap();
        f.wait_for(&format!("({}) === null", text("mark"))).await.unwrap();
        assert_eq!(page.evaluate(&text("duration")).await.unwrap(), "ongoing");
        f.world().close_event(10, T0 + 4_800).unwrap();
        f.wait_for(&format!("({}) === '5 s'", text("duration"))).await.unwrap();
        let focused = page
            .evaluate("(({ eventId, state }) => `${eventId} ${state}`)(document.activeElement.closest('.event-card')?.dataset ?? {})")
            .await
            .unwrap();
        assert_eq!(focused, "10 closed");

        assert_eq!(page.evaluate("window.__same_page").await.unwrap(), "yes", "no reload");
    })
    .await;
}

/// The requery after the first snapshot asks for every event, and once more some seconds later, because the verdict on one that
/// it listed can still change.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_requery_that_lists_a_filtered_event_is_repeated_once_for_all_events() {
    // The false alarm 4 is within a minute of the newest card, so the requery lists it.
    on_recent(world(), async |f| {
        shows(f, "5,1").await;
        f.wait_for(&format!("{REQUERIES} === 2")).await.unwrap();
        let requeries: Vec<_> = f
            .world()
            .event_queries()
            .into_iter()
            .filter(|q| q.to.is_none())
            .collect();
        assert_eq!(requeries.len(), 2);
        assert_eq!(requeries[0], requeries[1], "the same span");
        assert_eq!(requeries[0].show.as_deref(), Some("all"));
        shows(f, "5,1").await;
    })
    .await;
}

/// An event that the socket told is in the list although the page leaves it out, as the store can be behind. That a requery does
/// not list it either proves nothing yet. Once the store holds an event that began long after it, it was deleted, and it goes.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_event_that_a_new_load_leaves_out_stays_until_the_store_is_shown_to_be_past_it() {
    on_recent(world(), async |f| {
        shows(f, "5,1").await;
        f.world()
            .open_event(&motion(6, T0 - 4 * MIN, None))
            .unwrap();
        shows(f, "6,5,1").await;
        f.world().close_event(6, T0 - 4 * MIN + 2_000).unwrap();
        f.wait_for(&format!("{CARD_6}?.dataset.state === 'closed'"))
            .await
            .unwrap();
        // The requeries of the start are over, so those that follow are for this event.
        f.wait_for(&format!("{REQUERIES} === 2")).await.unwrap();
        f.world().delete_event(6);
        f.page()
            .evaluate(&format!("{SWITCH}.click()"))
            .await
            .unwrap();
        shows(f, "6,5,4,3,2,1").await;
        f.wait_for(&format!("{REQUERIES} === 3")).await.unwrap();
        f.world().open_event(&motion(7, T0 - 1_000, None)).unwrap();
        shows(f, "7,6,5,4,3,2,1").await;
        shows(f, "7,5,4,3,2,1").await;
        assert_eq!(f.page().evaluate(REQUERIES).await.unwrap(), 4);
        // Nor does the next load bring it back.
        f.page()
            .evaluate(&format!("{SWITCH}.click()"))
            .await
            .unwrap();
        shows(f, "7,5,1").await;
    })
    .await;
}
