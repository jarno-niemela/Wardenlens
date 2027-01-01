//! "Do not watch here" (task #942), through the real bundle in a real Chrome: an admin marks a street on the filter page, and an
//! event that was hidden because of it tells the area as its cause on the Recent page. Loopback only, synthetic cameras. Every wait
//! is a bounded condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::events::{FilterReason, Verdict};
use wardenlens_core::live::ClientClass;
use wardenlens_core::motion::{AreaMark, AreasEdit, FilterSwitch};
use wardenlens_core::user::Role;
use wardenlens_e2e::{EventSeed, Fixture, LiveHub, START_UNIX_MS, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "/cameras/cam-a/filter";
const WARNING: &str = "document.getElementById('filter-editor-warning')";
const SAVE_IS_OFF: &str =
    "document.getElementById('filter-editor-save').getAttribute('aria-disabled')";
const IS_CLOSED: &str = "document.getElementById('filter-editor') === null";
const TOLD: &str = "document.querySelector('[data-hook=\"not-watched\"]')?.textContent";

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn wait(f: &Fixture, condition: &str) {
    let is_so = f.wait_for(condition).await.is_ok();
    assert!(
        is_so,
        "{condition}: {}",
        eval(f, "document.body.textContent").await
    );
}

/// Runs `body` signed in as an admin, under the hang guard. Event 1 was hidden because of an area, event 2 as usual motion.
async fn run(is_live: bool, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let mut world = World::new()
            .with_user("user-1", Role::Admin)
            .and_then(|w| w.with_camera_and_sub("cam-a", "Garden path"))
            .and_then(|w| w.with_mask("cam-a"))
            .unwrap();
        for (id, reason) in [(1, FilterReason::NotWatched), (2, FilterReason::UsualMotion)] {
            let start = START_UNIX_MS - 600_000;
            let seed = EventSeed {
                id,
                camera: "cam-a",
                kind: "motion",
                started_at_ms: start,
                ended_at_ms: Some(start + 9_000),
            };
            world = world
                .with_judged_event(&seed, Verdict::Filtered(reason))
                .unwrap();
        }
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let f = if is_live {
            Fixture::start_live(world, ui, hub.settings(ClientClass::Local).unwrap()).await
        } else {
            Fixture::start(world, ui).await
        }
        .unwrap();
        f.run(async |f| {
            let emulate = json!({ "enabled": true });
            f.page()
                .send("Emulation.setFocusEmulationEnabled", emulate)
                .await
                .unwrap();
            f.open("/login").await.unwrap();
            wait(f, &format!("{READY} === 'login'")).await;
            let login = json!({ "username": "user-1", "password": password() }).to_string();
            let status = f
                .page()
                .evaluate_awaited(&format!(
                    "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
                ))
                .await
                .unwrap();
            assert_eq!(status, 200, "the login");
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// Brings `selector` to the middle of the window and clicks it.
async fn press(f: &Fixture, selector: &str) {
    to_the_middle(f, selector).await;
    click(&f.page(), f.browser().layers(), selector).await;
}

async fn to_the_middle(f: &Fixture, selector: &str) {
    wait(f, &format!("document.querySelector({selector:?}) !== null")).await;
    eval(f, &format!("(() => {{ document.querySelector({selector:?}).scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
}

/// Selects the rectangle with these corners with the mouse.
async fn select(f: &Fixture, corners: [[u32; 2]; 2]) {
    to_the_middle(f, "#filter-mask-surface").await;
    let kinds = ["mousePressed", "mouseMoved", "mouseReleased"];
    let [from, to] = corners;
    for (kind, [column, row]) in kinds.into_iter().zip([from, to, to]) {
        let at = eval(f, &format!("(() => {{ const b = document.getElementById('filter-mask-surface').getBoundingClientRect(); return [b.x + ({column} + 0.5) * b.width / 32, b.y + ({row} + 0.5) * b.height / 24]; }})()")).await;
        let params = json!({ "type": kind, "x": at.get(0), "y": at.get(1), "button": "left", "buttons": 1, "clickCount": 1 });
        f.page()
            .send("Input.dispatchMouseEvent", params)
            .await
            .unwrap();
    }
}

async fn stored(f: &Fixture) -> Value {
    f.page()
        .evaluate_awaited("fetch('/api/v1/cameras/cam-a/motion-mask').then((r) => r.json()).then((m) => [m.not_watched.length, m.not_watched[0], m.state])")
        .await
        .unwrap()
}

/// The first tool. Too much of the picture cannot be saved and more than half is warned of; what was saved is told on the page.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_admin_marks_a_street_that_is_not_watched() {
    run(false, async |f| {
        f.open(PAGE).await.unwrap();
        wait(f, &format!("{READY} === 'cameras'")).await;
        press(f, "#filter-edit").await;
        wait(f, "document.querySelector('.mask-tools button')?.textContent === 'Do not watch here'").await;
        let tool = "[data-tool=\"not_watched\"]";
        let meaning = eval(f, "document.getElementById('filter-tool-not_watched').textContent").await;
        let meaning = meaning.as_str().unwrap();
        assert!(meaning.contains("people neither") && meaning.contains("Recording goes on"));

        select(f, [[0, 0], [31, 21]]).await;
        press(f, tool).await;
        wait(f, &format!("{WARNING}.textContent.startsWith('This cannot be saved: only 64 squares')")).await;
        assert_eq!(eval(f, SAVE_IS_OFF).await, "true");
        press(f, "#filter-editor-save").await;
        assert_eq!(stored(f).await, json!([0, null, "learning"]));
        press(f, "#filter-editor-undo").await;
        wait(f, &format!("{WARNING}.hidden")).await;

        select(f, [[0, 0], [31, 12]]).await;
        press(f, tool).await;
        wait(f, &format!("{WARNING}.textContent.startsWith('More than half') && {SAVE_IS_OFF} === 'false'")).await;
        press(f, "#filter-editor-undo").await;

        select(f, [[0, 18], [31, 20]]).await;
        press(f, tool).await;
        wait(f, &format!("{WARNING}.hidden && {SAVE_IS_OFF} === 'false'")).await;
        press(f, "#filter-editor-save").await;
        wait(f, IS_CLOSED).await;
        assert_eq!(stored(f).await, json!([96, [0, 18], "active"]));
        wait(f, &format!("{TOLD} === '96 squares of the picture are not watched. Who moves only there is not reported, people neither.'")).await;
        // It is seen on the picture and named below it.
        let shown = "[document.querySelector('#filter-mask-grid path[data-kind=\"not_watched\"]').getBoundingClientRect().width > 100, document.querySelector('.mask-legend li[data-kind=\"not_watched\"] strong').textContent]";
        assert_eq!(eval(f, shown).await, json!([true, "Not watched"]));
    })
    .await;
}

/// "Not a false alarm" keeps this event, and the card says that the area hides the next one, with the way to it.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_event_hidden_by_such_an_area_tells_the_area_and_leads_to_it() {
    run(true, async |f| {
        let street = (0..32).map(|column| (AreaMark::NotWatched, column, 20));
        let edit = AreasEdit::new(street, FilterSwitch::On).unwrap();
        f.world().change_mask("cam-a", |m| m.edit(&edit)).unwrap();
        f.open("/recent").await.unwrap();
        wait(f, &format!("{READY} === 'recent'")).await;
        press(f, "#recent-show-filtered").await;
        let card = |id: u32, of: &str| format!(".event-card[data-event-id=\"{id}\"] {of}");
        let text = |id: u32, of: &str| format!("document.querySelector({:?})?.textContent", card(id, of));
        wait(f, &format!("{} === 'Filtered: only in an area you do not watch'", text(1, ".event-mark"))).await;
        let cause = text(1, "[data-hook=event-cause]");
        wait(f, &format!("{cause}.includes('The next event like this is hidden too')")).await;
        assert_eq!(eval(f, &format!("{} ?? null", text(2, "[data-hook=event-cause]"))).await, Value::Null);
        let links = "[1, 2].map((id) => [...document.querySelectorAll(`.event-card[data-event-id=\"${id}\"] .event-mask`)].map((a) => a.textContent))";
        assert_eq!(eval(f, links).await, json!([["Change the area"], ["What is usual motion here"]]));

        press(f, &card(1, "[data-hook=event-real]")).await;
        wait(f, &format!("{} === 'Saved: not a false alarm.'", text(1, ".event-review-text"))).await;
        wait(f, &format!("{cause}.includes('The next event like this is hidden too')")).await;
        press(f, &card(1, ".event-mask")).await;
        wait(f, &format!("location.pathname === '{PAGE}' && {TOLD}?.startsWith('32 squares')")).await;
    })
    .await;
}
