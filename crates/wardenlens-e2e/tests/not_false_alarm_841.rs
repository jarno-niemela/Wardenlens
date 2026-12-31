//! "Not a false alarm" on the Recent page (task #841, ADR 0017 section 7), through the real bundle in a real Chrome and the
//! real `wardenlens-api` route over the fake world's events: by mouse, touch and keyboard, for an admin and not for a viewer,
//! when it fails, and when the socket is faster than the answer. Synthetic data, loopback only, no sleeps: every wait is a
//! condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::{Value, json};
use wardenlens_core::events::{FilterReason, Verdict};
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, LiveHub, START_UNIX_MS, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('recent-page')";
const IDS: &str =
    "[...document.querySelectorAll('.event-card')].map((e) => e.dataset.eventId).join()";
/// The cards that have the button.
const OFFERED: &str = "[...document.querySelectorAll('.event-card')].filter((e) => e.querySelector('[data-hook=event-real]')).map((e) => e.dataset.eventId).join()";
/// The cards that have the block around the button and its text, hidden or not.
const WITH_BLOCK: &str = "[...document.querySelectorAll('.event-card')].filter((e) => e.querySelector('.event-review, .event-review-text')).map((e) => e.dataset.eventId).join()";
const FITS: &str = "document.documentElement.scrollWidth <= innerWidth";
const FAILED: &str = "No confirmation that it was saved. Try again.";
const SAVED: &str = "Saved: not a false alarm.";

/// Events 1 to 5, a minute apart: 1 not judged, 2 to 4 false alarms of each reason, 5 real.
fn world() -> World {
    let mut world = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_user("admin-1", Role::Admin)
        .unwrap()
        .with_camera("cam-1", "Garden")
        .unwrap()
        .with_mask("cam-1")
        .unwrap();
    let verdicts = [
        Verdict::None,
        Verdict::Filtered(FilterReason::UsualMotion),
        Verdict::Filtered(FilterReason::Streak),
        Verdict::Filtered(FilterReason::LightChange),
        Verdict::Real,
    ];
    for (id, verdict) in (1_u64..).zip(verdicts) {
        let start = START_UNIX_MS - (10 - i64::try_from(id).unwrap()) * 60_000;
        let seed = EventSeed {
            id,
            camera: "cam-1",
            kind: "motion",
            started_at_ms: start,
            ended_at_ms: Some(start + 9_000),
        };
        world = world.with_judged_event(&seed, verdict).unwrap();
    }
    world
}

/// Runs `body` as `user` on the Recent page with the filtered events shown.
async fn on_recent(user: &str, width: u32, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let ui = dist::load_default().unwrap();
        let f = Fixture::start_live(world(), ui, live).await.unwrap();
        f.run(async |f| {
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            let login = json!({ "username": user, "password": password() }).to_string();
            let status = f
                .page()
                .evaluate_awaited(&format!(
                    "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
                ))
                .await
                .unwrap();
            assert_eq!(status, 200, "the login");
            f.set_view(width, Theme::Light).await.unwrap();
            open_recent(f).await;
            show_filtered(f).await;
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

async fn open_recent(f: &Fixture) {
    f.open("/recent").await.unwrap();
    f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
    f.wait_for(&format!(
        "{PAGE}.dataset.load === 'ready' && {PAGE}.dataset.live === 'synced'"
    ))
    .await
    .unwrap();
}

async fn show_filtered(f: &Fixture) {
    eval(f, "document.getElementById('recent-show-filtered').click()").await;
    wait(f, &format!("{IDS} === '5,4,3,2,1'")).await;
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn wait(f: &Fixture, condition: &str) {
    f.wait_for(condition).await.unwrap();
}

fn card(id: u64) -> String {
    format!("document.querySelector('.event-card[data-event-id=\"{id}\"]')")
}

fn button(id: u64) -> String {
    format!("{}.querySelector('[data-hook=event-real]')", card(id))
}

/// The condition that the card says `text` and has the button or not.
fn says(id: u64, text: &str, has_button: bool) -> String {
    let (card, button) = (card(id), button(id));
    format!(
        "{card}.querySelector('.event-review-text').textContent === {text:?} && ({button} !== null) === {has_button}"
    )
}

fn has_focus(id: u64) -> String {
    format!(
        "document.activeElement === {}.querySelector('a.event-link')",
        card(id)
    )
}

async fn key(f: &Fixture, key: &str, code: u32, text: Option<&str>) {
    for kind in ["keyDown", "keyUp"] {
        let mut event =
            json!({ "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": code });
        if let (Some(fields), Some(text), "keyDown") = (event.as_object_mut(), text, kind) {
            fields.insert("text".to_owned(), json!(text));
        }
        f.page()
            .send("Input.dispatchKeyEvent", event)
            .await
            .unwrap();
    }
}

/// The middle of the button of event `id`, in view.
async fn middle(f: &Fixture, id: u64) -> (f64, f64) {
    let b = button(id);
    let at = eval(
        f,
        &format!("(() => {{ {b}.scrollIntoView({{ block: 'center' }}); const r = {b}.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()"),
    )
    .await;
    let n = |i: usize| at.get(i).and_then(Value::as_f64).unwrap();
    (n(0), n(1))
}

fn corrections(f: &Fixture, id: u64) -> usize {
    let path = format!("/api/v1/events/{id}/verdict");
    let requests = f.world().requests();
    requests.iter().filter(|r| **r == path).count()
}

/// Tab goes from the card to its button; Enter keeps the card, says so and leaves the focus on the card. The event is an ordinary
/// one after a reload, and each card with the button leads to the filter page of its camera too.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_admin_keeps_an_event_with_the_keyboard() {
    on_recent("admin-1", 360, async |f| {
        assert_eq!(eval(f, OFFERED).await, "4,3,2");
        assert_eq!(eval(f, FITS).await, true, "a phone");
        let heights = eval(f, "[...document.querySelectorAll('[data-hook=event-real]')].every((b) => b.getBoundingClientRect().height >= 44)").await;
        assert_eq!(heights, true, "big enough to press");
        assert_eq!(eval(f, "document.querySelectorAll('.event-mask').length").await, 3, "a link beside each button");
        let described = format!("document.getElementById({}.getAttribute('aria-describedby')).textContent.includes('Garden')", button(3));
        assert_eq!(eval(f, &described).await, true, "which event a screen reader reads");
        let links = "[...document.querySelectorAll('.event-mask')].map((a) => a.getAttribute('aria-describedby') !== null && a.getAttribute('aria-describedby') === a.closest('.event-card').querySelector('[data-hook=event-real]').getAttribute('aria-describedby'))";
        assert_eq!(eval(f, links).await, json!([true, true, true]), "the link says the same");

        eval(f, &format!("{}.querySelector('a.event-link').focus()", card(3))).await;
        key(f, "Tab", 9, None).await;
        wait(f, &format!("document.activeElement === {}", button(3))).await;
        eval(f, "window.focusAsked = []; HTMLElement.prototype.focus = new Proxy(HTMLElement.prototype.focus, { apply(f, on, args) { window.focusAsked.push(args[0]?.preventScroll === true); return Reflect.apply(f, on, args); } }); true").await;
        key(f, "Enter", 13, Some("\r")).await;
        wait(f, &says(3, SAVED, false)).await;
        wait(f, &has_focus(3)).await;
        assert_eq!(eval(f, "window.focusAsked.join()").await, "true", "the page does not jump");
        assert_eq!(eval(f, IDS).await, "5,4,3,2,1", "the card stays in its place");
        assert_eq!(eval(f, OFFERED).await, "4,2");
        assert_eq!(eval(f, &format!("{}.querySelector('.event-mark')", card(3))).await, Value::Null);

        open_recent(f).await;
        wait(f, &format!("{IDS} === '5,3,1'")).await;
        assert_eq!(corrections(f, 3), 1);
    })
    .await;
}

/// From a filtered card to what the camera has learned, and back.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_filtered_card_leads_to_the_filter_page_of_its_camera() {
    on_recent("admin-1", 1280, async |f| {
        let link = ".event-card[data-event-id=\"3\"] .event-mask";
        eval(f, &format!("(() => {{ document.querySelector({link:?}).scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
        common::click(&f.page(), f.browser().layers(), link).await;
        wait(f, "location.pathname === '/cameras/cam-1/filter' && document.getElementById('filter-page')?.dataset.cameraId === 'cam-1'").await;
        wait(f, "document.getElementById('filter-state')?.dataset.state === 'learning'").await;
        assert_eq!(corrections(f, 3), 0, "the link changes nothing");
        eval(f, "(() => { history.back(); return true; })()").await;
        wait(f, "location.pathname === '/recent' && document.querySelectorAll('.event-card').length > 0").await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_mouse_click_and_a_tap_do_the_same() {
    on_recent("admin-1", 1280, async |f| {
        assert_eq!(eval(f, FITS).await, true, "a desktop");
        let page = f.page();
        let (x, y) = middle(f, 2).await;
        for kind in ["mousePressed", "mouseReleased"] {
            page.send(
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
            )
            .await
            .unwrap();
        }
        wait(f, &says(2, SAVED, false)).await;
        assert_eq!(
            eval(f, "location.pathname").await,
            "/recent",
            "the card's link was not followed"
        );

        f.set_view(360, Theme::Dark).await.unwrap();
        page.send(
            "Emulation.setTouchEmulationEnabled",
            json!({ "enabled": true, "maxTouchPoints": 1 }),
        )
        .await
        .unwrap();
        let (x, y) = middle(f, 4).await;
        for (kind, points) in [
            ("touchStart", json!([{ "x": x, "y": y }])),
            ("touchEnd", json!([])),
        ] {
            page.send(
                "Input.dispatchTouchEvent",
                json!({ "type": kind, "touchPoints": points }),
            )
            .await
            .unwrap();
        }
        wait(f, &says(4, SAVED, false)).await;
        assert_eq!(eval(f, "location.pathname").await, "/recent");
        assert_eq!((corrections(f, 2), corrections(f, 4)), (1, 1));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_viewer_has_no_button() {
    on_recent("viewer-1", 360, async |f| {
        assert_eq!(eval(f, OFFERED).await, "");
        assert_eq!(eval(f, WITH_BLOCK).await, "", "not even a hidden block");
    })
    .await;
}

/// The card, its button and the focus stay, the card says what happened, and the next try works.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_failed_click_says_so_and_the_card_stays() {
    on_recent("admin-1", 360, async |f| {
        let path = "/api/v1/events/3/verdict";
        f.world().answer_503_on(path);
        eval(f, &format!("{}.focus()", button(3))).await;
        key(f, "Enter", 13, Some("\r")).await;
        wait(f, &says(3, FAILED, true)).await;
        assert_eq!(eval(f, IDS).await, "5,4,3,2,1");
        assert_eq!(eval(f, OFFERED).await, "4,3,2");
        let mark = format!("{}.querySelector('.event-mark').textContent", card(3));
        assert_eq!(
            eval(f, &mark).await,
            "Filtered: probably an insect or rain close to the camera"
        );
        assert_eq!(
            eval(f, &format!("document.activeElement === {}", button(3))).await,
            true
        );
        let role = format!(
            "{}.querySelector('.event-review-text').getAttribute('role')",
            card(3)
        );
        assert_eq!(eval(f, &role).await, "status", "a screen reader says it");
        assert_eq!(eval(f, FITS).await, true);

        f.world().stop_answering_503_on(path);
        key(f, "Enter", 13, Some("\r")).await;
        wait(f, &says(3, SAVED, false)).await;

        // Stored after all, or by somebody else: the card does not go on saying that it failed.
        f.world().answer_503_on("/api/v1/events/4/verdict");
        eval(f, &format!("{}.click()", button(4))).await;
        wait(f, &says(4, FAILED, true)).await;
        f.world().judge_event(4, Verdict::Real).unwrap();
        wait(f, &says(4, SAVED, false)).await;

        // Deleted meanwhile by the retention.
        f.world().delete_event(2);
        eval(f, &format!("{}.click()", button(2))).await;
        wait(
            f,
            &says(2, "Not saved: the event is no longer stored.", true),
        )
        .await;
        assert_eq!(eval(f, IDS).await, "5,4,3,2,1");
    })
    .await;
}

/// While the answer is on its way a second click does nothing, and what the socket tells first counts.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_second_click_does_nothing_and_the_socket_can_be_faster_than_the_answer() {
    on_recent("admin-1", 360, async |f| {
        f.world().hold_corrections(true);
        eval(f, &format!("{}.focus()", button(3))).await;
        key(f, "Enter", 13, Some("\r")).await;
        wait(f, &says(3, "Saving\u{2026}", true)).await;
        assert_eq!(
            eval(f, &format!("{}.getAttribute('aria-disabled')", button(3))).await,
            "true"
        );
        key(f, "Enter", 13, Some("\r")).await;
        f.world()
            .wait_for_path_requests("/api/v1/events/3/verdict", 1)
            .await;

        f.world().judge_event(3, Verdict::Real).unwrap();
        wait(f, &says(3, "Saving\u{2026}", false)).await;
        wait(f, &has_focus(3)).await;
        f.world().hold_corrections(false);
        wait(f, &says(3, SAVED, false)).await;
        assert_eq!(corrections(f, 3), 1);
    })
    .await;
}

/// The answer is enough: the card does not depend on a socket that says nothing.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_answer_alone_changes_the_card() {
    on_recent("admin-1", 360, async |f| {
        f.world().silence_corrections();
        eval(f, &format!("{}.click()", button(3))).await;
        wait(f, &says(3, SAVED, false)).await;
        assert_eq!(eval(f, OFFERED).await, "4,2");
    })
    .await;
}

/// The user has gone on after a failure; that somebody else corrects the event later does not take the focus to this card.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_focus_does_not_go_to_a_card_that_the_user_has_left() {
    on_recent("admin-1", 360, async |f| {
        f.world().answer_503_on("/api/v1/events/3/verdict");
        eval(f, &format!("{}.focus()", button(3))).await;
        key(f, "Enter", 13, Some("\r")).await;
        wait(f, &says(3, FAILED, true)).await;
        eval(f, "document.activeElement.blur()").await;
        f.world().judge_event(3, Verdict::Real).unwrap();
        wait(f, &says(3, SAVED, false)).await;
        // The same for the next card, whose button has the focus: by then the page would have moved it for the first one too.
        eval(
            f,
            &format!(
                "window.first = document.activeElement === document.body; {}.focus()",
                button(2)
            ),
        )
        .await;
        f.world().judge_event(2, Verdict::Real).unwrap();
        wait(f, &has_focus(2)).await;
        assert_eq!(
            eval(f, "window.first").await,
            true,
            "the focus stayed on the page"
        );
    })
    .await;
}

/// The card goes while its request runs: the answer finds no card, and the event comes back as an ordinary one.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_filtered_events_can_be_hidden_while_one_is_saved() {
    on_recent("admin-1", 360, async |f| {
        f.world().hold_corrections(true);
        eval(f, &format!("{}.click()", button(3))).await;
        wait(f, &says(3, "Saving\u{2026}", true)).await;
        let switch = "document.getElementById('recent-show-filtered').click()";
        eval(f, switch).await;
        wait(f, &format!("{IDS} === '5,1'")).await;
        f.world().hold_corrections(false);
        wait(f, &format!("{IDS} === '5,3,1'")).await;
        assert_eq!(eval(f, OFFERED).await, "");
        eval(f, switch).await;
        wait(f, &format!("{IDS} === '5,4,3,2,1'")).await;
        assert_eq!(eval(f, OFFERED).await, "4,2");
        assert_eq!(corrections(f, 3), 1);
    })
    .await;
}

/// A card has the block only once it was offered the button, and then keeps it: a screen reader says a text only if its live region
/// was there before.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_block_is_there_only_for_a_false_alarm_and_outlives_its_button() {
    on_recent("admin-1", 360, async |f| {
        assert_eq!(eval(f, WITH_BLOCK).await, "4,3,2");
        eval(f, &format!("window.region = {}.querySelector('[role=status]'); true", card(3))).await;
        eval(f, &format!("{}.click()", button(3))).await;
        wait(f, &says(3, SAVED, false)).await;
        let same = format!("window.region.isConnected && window.region === {}.querySelector('[role=status]') && window.region.getClientRects().length > 0 && window.region.textContent", card(3));
        assert_eq!(eval(f, &same).await, SAVED, "said in the region that was there before");
        // One that turns real without a click keeps an empty block that nobody sees.
        f.world().judge_event(2, Verdict::Real).unwrap();
        wait(f, &format!("{} === null", button(2))).await;
        assert_eq!(eval(f, WITH_BLOCK).await, "4,3,2");
        let seen = format!("{}.querySelector('.event-review').getClientRects().length", card(2));
        assert_eq!(eval(f, &seen).await, 0);
        // And a card of its own page load has none.
        open_recent(f).await;
        wait(f, &format!("{IDS} === '5,3,2,1'")).await;
        assert_eq!(eval(f, WITH_BLOCK).await, "");
    })
    .await;
}
