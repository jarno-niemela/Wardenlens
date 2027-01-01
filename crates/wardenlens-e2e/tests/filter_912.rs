//! The page with the false-alarm filter of one camera (task #912), through the real Leptos bundle in a real Chrome and the real
//! mask routes over the real mask of the core. Loopback only, an ephemeral port, synthetic cameras. Every wait is a bounded
//! condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, centre, click, focus, press, press_enter};
use serde_json::{Value, json};
use wardenlens_core::events::VerdictCounts;
use wardenlens_core::motion::{
    AreaMark, AreasEdit, FilterSwitch, LearningProgress, MaskError, ModeProgress, NotAnalysed,
};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, NextWrite, SeededMask, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const STATE: &str = "document.getElementById('filter-state')?.dataset.state";
const CHANGE: &str = "document.getElementById('filter-change')?.dataset.change";
const CHECKED: &str = "document.getElementById('filter-switch')?.getAttribute('aria-checked')";
const NOTICE: &str = "document.getElementById('filter-notice').textContent";
const PAGE: &str = "/cameras/cam-a/filter";
const ROUTE: &str = "/api/v1/cameras/cam-a/motion-mask";
/// The host `World` gives every camera.
const HOST: &str = "192.0.2.10";

/// One added area, so that the filter is active.
fn areas(filter: FilterSwitch) -> AreasEdit {
    AreasEdit::new([(AreaMark::Added, 3, 4)], filter).unwrap()
}

fn make_active(mask: &mut SeededMask) {
    mask.edit(&areas(FilterSwitch::On));
    mask.counts = VerdictCounts {
        real: 1_204,
        none: 31,
        filtered: [87, 12, 3, 0],
    };
    mask.progress = Some(LearningProgress {
        blocks: 3,
        hours: 7,
        slots: 2,
        day: ModeProgress {
            learned_cells: 12,
            moved_cells: 8,
            most_hours: 4,
        },
        infrared: ModeProgress {
            learned_cells: 0,
            moved_cells: 1,
            most_hours: 6,
        },
    });
}

fn world() -> World {
    let world = World::new()
        .with_user("admin-1", Role::Admin)
        .and_then(|w| w.with_user("viewer-1", Role::Viewer))
        .and_then(|w| w.with_camera("cam-a", "Garden path behind the workshop, facing the gate"))
        .and_then(|w| w.with_camera("cam-b", "Garage"))
        .and_then(|w| w.with_mask("cam-a"))
        .and_then(|w| w.with_mask("cam-b"))
        .unwrap();
    world.change_mask("cam-a", make_active).unwrap();
    world
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn wait(f: &Fixture, condition: &str) {
    f.wait_for(condition).await.unwrap();
}

async fn ready(f: &Fixture, route: &str) {
    wait(f, &format!("{READY} === '{route}'")).await;
}

async fn sign_in(f: &Fixture, user: &str) {
    f.open("/login").await.unwrap();
    ready(f, "login").await;
    let body = json!({ "username": user, "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

async fn open(f: &Fixture, path: &str) {
    f.open(path).await.unwrap();
    ready(f, "cameras").await;
}

/// Runs `body` signed in as `user`, under the hang guard.
async fn with_user(user: &str, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let f = Fixture::start(world(), dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            f.page()
                .send(
                    "Emulation.setFocusEmulationEnabled",
                    json!({ "enabled": true }),
                )
                .await
                .unwrap();
            sign_in(f, user).await;
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

async fn press_switch(f: &Fixture) {
    eval(
        f,
        "(() => { document.getElementById('filter-switch').scrollIntoView({ block: 'center' }); return true; })()",
    )
    .await;
    click(&f.page(), f.browser().layers(), "#filter-switch").await;
}

/// How often the page has read or written the filter.
fn requests(f: &Fixture) -> usize {
    let requests = f.world().requests();
    requests.iter().filter(|path| *path == ROUTE).count()
}

async fn tap(f: &Fixture, selector: &str) {
    eval(
        f,
        &format!(
            "(() => {{ document.querySelector({selector:?}).scrollIntoView({{ block: 'center' }}); return true; }})()"
        ),
    )
    .await;
    let page = f.page();
    let (x, y) = centre(&page, selector).await;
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
}

/// From the Cameras page with the mouse, a finger and the keyboard; the address alone brings the page back.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn every_camera_links_to_its_filter_page_which_survives_a_reload() {
    with_user("viewer-1", async |f| {
        let link = |id: &str| format!("li[data-camera-id=\"{id}\"] [data-hook=\"camera-filter\"]");
        let shows = |id: &str| {
            format!("location.pathname === '/cameras/{id}/filter' && {READY} === 'cameras' && document.getElementById('filter-page')?.dataset.cameraId === '{id}' && {STATE} !== undefined")
        };
        let page = f.page();
        open(f, "/cameras").await;
        f.set_view(1280, Theme::Light).await.unwrap();
        assert_eq!(
            eval(f, "[...document.querySelectorAll('[data-hook=\"camera-filter\"]')].map((a) => [a.textContent, a.getAttribute('aria-label')])").await,
            json!([
                ["False-alarm filter", "False-alarm filter: Garden path behind the workshop, facing the gate"],
                ["False-alarm filter", "False-alarm filter: Garage"]
            ])
        );
        click(&page, f.browser().layers(), &link("cam-b")).await;
        wait(f, &shows("cam-b")).await;
        assert_eq!(eval(f, "document.querySelector('h1').textContent").await, "False-alarm filter: Garage");
        assert_eq!(
            eval(f, "document.querySelector('nav [aria-current=\"page\"]')?.getAttribute('href')").await,
            "/cameras",
            "the page belongs to Cameras"
        );

        click(&page, f.browser().layers(), ".filter-back a").await;
        wait(f, "location.pathname === '/cameras' && document.querySelectorAll('.camera-card').length === 2").await;
        f.set_view(360, Theme::Light).await.unwrap();
        tap(f, &link("cam-a")).await;
        wait(f, &shows("cam-a")).await;

        open(f, "/cameras").await;
        focus(f, "li[data-camera-id=\"cam-b\"] [data-hook=\"camera-archive\"]").await;
        press(&page, "Tab", 9, false).await;
        press_enter(&page).await;
        wait(f, &shows("cam-b")).await;

        // A new document at the same address.
        eval(f, "(() => { location.reload(); return true; })()").await;
        wait(f, &shows("cam-b")).await;
    })
    .await;
}

/// The words, the numbers and since when. The camera's address is served to the page and never shown by it.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_viewer_reads_everything_and_has_no_switch() {
    with_user("viewer-1", async |f| {
        open(f, PAGE).await;
        let text = eval(f, "document.getElementById('filter-page').innerText").await;
        let text = text.as_str().unwrap();
        for part in [
            "False-alarm filter: Garden path behind the workshop, facing the gate",
            "Active",
            "Only an administrator can switch the filter.",
            "Recording goes on whether the filter is on or off.",
            "31 hours of video watched.",
            "By day: 12 squares learned. 8 more squares have moved. The furthest has 4 of the 6 hours it needs.",
            "In infrared, at night: nothing learned yet. 1 more square has moved. The furthest has enough hours.",
            "Since the service started, 2026-01-15 12:00:00 UTC.",
        ] {
            assert!(text.contains(part), "{part:?} is missing in {text}");
        }
        assert_eq!(
            eval(f, "[...document.querySelectorAll('#filter-counts dd')].map((d) => d.textContent)").await,
            json!(["1,204", "87", "12", "3", "0", "31"])
        );
        assert_eq!(
            eval(f, "[[...document.querySelectorAll('[role=\"switch\"]')].map((s) => s.id), document.getElementById('filter-change')]").await,
            json!([["filter-mask-switch"], null]),
            "only the one that shows and hides the areas (#832)"
        );
        let document = eval(f, "document.documentElement.outerHTML").await;
        assert!(!document.as_str().unwrap().contains(HOST), "the address of the camera is on the page");
        assert_eq!(requests(f), 1, "one read");
    })
    .await;
}

/// With the keyboard alone, and as a screen reader gets it. What is sent keeps the areas.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_admin_switches_the_filter_off_and_on() {
    with_user("admin-1", async |f| {
        let page = f.page();
        open(f, PAGE).await;
        wait(f, &format!("{CHECKED} === 'true'")).await;
        let tree = page
            .send("Accessibility.getFullAXTree", json!({}))
            .await
            .unwrap();
        let switches: Vec<_> = tree["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["role"]["value"] == "switch")
            .map(|n| n["name"]["value"].clone())
            .collect();
        assert_eq!(
            switches,
            [
                json!("Hide false alarms"),
                json!("Show the areas on the picture")
            ]
        );

        focus(f, "#filter-switch").await;
        press_enter(&page).await;
        wait(
            f,
            &format!("{CHANGE} === 'saved' && {CHECKED} === 'false' && {STATE} === 'off'"),
        )
        .await;
        assert_eq!(
            eval(
                f,
                "[document.getElementById('filter-change').textContent, document.activeElement.id]"
            )
            .await,
            json!(["Saved: the filter is off.", "filter-switch"]),
            "the focus stays"
        );
        press_enter(&page).await;
        // `active` again: the added area is still there.
        wait(
            f,
            &format!("{CHANGE} === 'saved' && {CHECKED} === 'true' && {STATE} === 'active'"),
        )
        .await;
        assert_eq!(requests(f), 3, "one read and two writes");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_failed_change_leaves_the_switch_and_a_conflict_asks_again() {
    with_user("admin-1", async |f| {
        open(f, PAGE).await;
        let fail = |error| {
            f.world()
                .change_mask("cam-a", |mask| {
                    mask.next_write = Some(NextWrite::Fails(error));
                })
                .unwrap();
        };
        fail(MaskError::Unavailable);
        press_switch(f).await;
        wait(f, &format!("{CHANGE} === 'refused'")).await;
        assert_eq!(
            eval(
                f,
                &format!(
                    "[{CHECKED}, {STATE}, document.getElementById('filter-change').textContent]"
                )
            )
            .await,
            json!([
                "true",
                "active",
                "Not changed: the server cannot save it just now. Try again in a moment."
            ])
        );

        // Another admin has changed an area since the page read it.
        f.world()
            .change_mask("cam-a", |mask| mask.edit(&areas(FilterSwitch::On)))
            .unwrap();
        press_switch(f).await;
        wait(f, &format!("{CHANGE} === 'ask-again'")).await;
        assert_eq!(eval(f, CHECKED).await, "true");
        press_switch(f).await;
        wait(f, &format!("{CHANGE} === 'saved' && {CHECKED} === 'false'")).await;

        // Another admin has switched it on: nothing is left to ask.
        f.world()
            .change_mask("cam-a", |mask| mask.edit(&areas(FilterSwitch::On)))
            .unwrap();
        press_switch(f).await;
        wait(
            f,
            &format!("{CHANGE} === 'already-so' && {CHECKED} === 'true'"),
        )
        .await;
    })
    .await;
}

/// The page waits by itself, and tells the end of a write that had no result: saved, or not.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_change_without_an_answer_has_its_own_text_and_ends_by_itself() {
    with_user("admin-1", async |f| {
        for (is_stored, change, checked) in [(true, "saved", "false"), (false, "no-effect", "false")] {
            f.world()
                .change_mask("cam-a", |mask| mask.next_write = Some(NextWrite::HasNoResult))
                .unwrap();
            open(f, PAGE).await;
            let before = eval(f, CHECKED).await;
            press_switch(f).await;
            wait(f, &format!("{CHANGE} === 'unconfirmed' && {STATE} === 'loading'")).await;
            assert_eq!(
                eval(f, "[document.getElementById('filter-switch').getAttribute('aria-disabled'), document.getElementById('filter-change').textContent]").await,
                json!(["true", "The server has not said yet whether the change is saved. It may still come. This page keeps looking and tells you."])
            );
            assert_eq!(eval(f, CHECKED).await, before, "as it was last known");
            f.world()
                .change_mask("cam-a", |mask| mask.end_write(is_stored))
                .unwrap();
            wait(f, &format!("{CHANGE} === '{change}' && {CHECKED} === '{checked}'")).await;
        }
    })
    .await;
}

/// The server takes the request and never answers. The page gives up by itself, first on the write and then on its next read.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_request_that_never_ends_is_given_up() {
    with_user("admin-1", async |f| {
        open(f, PAGE).await;
        // Only the limit for an answer is shortened.
        eval(f, "(() => { const real = window.setTimeout; window.setTimeout = (run, ms, ...rest) => real.call(window, run, ms === 15000 ? 50 : ms, ...rest); window.fetch = () => new Promise(() => {}); return true; })()").await;
        press_switch(f).await;
        wait(f, &format!("{CHANGE} === 'unconfirmed'")).await;
        wait(f, "!!document.getElementById('filter-retry')").await;
        assert_eq!(
            eval(f, &format!("[{NOTICE}, {CHANGE}, {CHECKED}, {STATE}]")).await,
            json!(["No connection to the server. Check the network of this device and try again.", "unconfirmed", "true", "active"])
        );
    })
    .await;
}

/// Nobody sees a hidden page, so it asks for nothing; when it is seen again it asks once, and goes on.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_hidden_page_does_not_look_again() {
    with_user("viewer-1", async |f| {
        let set = |state: &str| format!("(() => {{ Object.defineProperty(document, 'visibilityState', {{ configurable: true, get: () => '{state}' }}); document.dispatchEvent(new Event('visibilitychange')); return true; }})()");
        f.world().change_mask("cam-a", |m| m.not_analysed = Some(NotAnalysed::WarmingUp)).unwrap();
        open(f, PAGE).await;
        // The pause is 50 ms here, and the page tells when one has ended.
        eval(f, "(() => { const real = window.setTimeout; window.__pauses = 0; window.setTimeout = (run, ms, ...rest) => real.call(window, (...a) => { if (ms === 3000) window.__pauses += 1; run(...a); }, ms === 3000 ? 50 : ms, ...rest); return true; })()").await;
        wait(f, "window.__pauses >= 2").await;
        eval(f, &set("hidden")).await;
        // The pause that was running ends, and no other begins.
        let quiet = "(() => { const now = window.__pauses; if (window.__last !== now) { window.__last = now; window.__since = performance.now(); } return performance.now() - window.__since > 500; })()";
        wait(f, quiet).await;
        let before = requests(f);
        wait(f, "performance.now() - window.__since > 1000").await;
        assert_eq!(requests(f), before, "a hidden page asks for nothing");
        eval(f, "(() => { window.__last = window.__pauses; return true; })()").await;
        eval(f, &set("visible")).await;
        wait(f, "window.__pauses >= window.__last + 2").await;
        assert!(requests(f) > before);
    })
    .await;
}

/// With the keyboard: the page says that it reads, and the focus is not lost with the button.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn trying_again_says_so_and_leaves_the_focus_at_the_heading() {
    with_user("viewer-1", async |f| {
        open(f, "/cameras").await;
        eval(f, "(() => { const real = window.fetch; window.__fail = true; window.fetch = (...a) => { const url = typeof a[0] === 'string' ? a[0] : a[0].url; if (!url.endsWith('/motion-mask')) return real(...a); return window.__fail ? Promise.reject(new TypeError('gone')) : new Promise((go) => { window.__go = () => { go(real(...a)); return true; }; }); }; return true; })()").await;
        f.set_view(1280, Theme::Light).await.unwrap();
        click(&f.page(), f.browser().layers(), "li[data-camera-id=\"cam-a\"] [data-hook=\"camera-filter\"]").await;
        wait(f, "!!document.getElementById('filter-retry')").await;
        eval(f, "(() => { window.__fail = false; return true; })()").await;
        focus(f, "#filter-retry").await;
        press_enter(&f.page()).await;
        wait(f, "typeof window.__go === 'function'").await;
        wait(f, &format!("{NOTICE} === 'Loading\u{2026}'")).await;
        assert_eq!(eval(f, "document.activeElement.id").await, "filter-retry");
        eval(f, "window.__go()").await;
        wait(f, &format!("{STATE} === 'active' && document.getElementById('filter-retry') === null")).await;
        wait(f, "document.activeElement.tagName === 'H1'").await;
    })
    .await;
}

/// Each state comes from the real route; the texts have native tests.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_page_tells_the_state_the_server_has() {
    with_user("admin-1", async |f| {
        type Change = fn(&mut SeededMask);
        let states: [(Change, &str, &str); 5] = [
            (|m| m.edit(&AreasEdit::new([], FilterSwitch::On).unwrap()), "learning", "Learning"),
            (
                |m| {
                    let all = (0..32).flat_map(|x| (0..12).map(move |y| (AreaMark::Added, x, y)));
                    m.edit(&AreasEdit::new(all, FilterSwitch::On).unwrap());
                },
                "too_large",
                "Not filtering",
            ),
            (|m| m.not_analysed = Some(NotAnalysed::NoSubStream), "no_sub_stream", "Not working"),
            (|m| m.not_analysed = Some(NotAnalysed::WarmingUp), "warming_up", "Starting"),
            (|m| m.is_unreadable = true, "areas_unreadable", "Not working"),
        ];
        f.set_view(360, Theme::Dark).await.unwrap();
        for (change, name, title) in states {
            f.world().change_mask("cam-a", change).unwrap();
            open(f, PAGE).await;
            assert_eq!(
                eval(f, &format!("[{STATE}, document.querySelector('.filter-title').textContent, document.documentElement.scrollWidth > innerWidth]")).await,
                json!([name, title, false])
            );
        }
        // The areas cannot be read, so there is no switch to show.
        assert_eq!(eval(f, "document.getElementById('filter-switch')").await, Value::Null);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_unknown_camera_and_a_lost_connection_have_their_own_texts() {
    with_user("admin-1", async |f| {
        open(f, "/cameras/cam-x/filter").await;
        assert_eq!(
            eval(f, &format!("[{NOTICE}, document.getElementById('filter-retry'), document.getElementById('filter-state')]")).await,
            json!(["There is no camera at this address. The Cameras page lists them all.", null, null])
        );

        open(f, "/cameras").await;
        // Every card is inside the window, for the click.
        f.set_view(1280, Theme::Light).await.unwrap();
        eval(f, "(() => { window.__fetch = window.fetch; window.fetch = () => Promise.reject(new TypeError('offline')); return true; })()").await;
        click(&f.page(), f.browser().layers(), "li[data-camera-id=\"cam-b\"] [data-hook=\"camera-filter\"]").await;
        wait(f, "!!document.getElementById('filter-retry')").await;
        assert_eq!(
            eval(f, NOTICE).await,
            "No connection to the server. Check the network of this device and try again."
        );
        eval(f, "(() => { window.fetch = window.__fetch; return true; })()").await;
        click(&f.page(), f.browser().layers(), "#filter-retry").await;
        wait(f, &format!("{STATE} === 'learning' && document.getElementById('filter-notice').hidden")).await;
    })
    .await;
}

/// The session ends while the page is open: the login page says why it is there and leads back. Who signs out is not told so.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_expired_login_says_so_and_a_sign_out_does_not() {
    with_user("admin-1", async |f| {
        open(f, PAGE).await;
        // The live picture (#832) would find out first: a hidden page asks for none, so it is the press that does.
        eval(f, "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()").await;
        f.world().end_sessions();
        press_switch(f).await;
        ready(f, "login").await;
        assert_eq!(
            eval(f, "[document.getElementById('login-ended')?.textContent, location.pathname + location.search]").await,
            json!([
                "Your sign-in has ended. Sign in again to go on where you were.",
                "/login?next=%2Fcameras%2Fcam-a%2Ffilter"
            ])
        );

        sign_in(f, "admin-1").await;
        open(f, PAGE).await;
        eval(f, "(() => { document.getElementById('logout-button').click(); return true; })()").await;
        ready(f, "login").await;
        assert_eq!(eval(f, "document.getElementById('login-ended')").await, Value::Null);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_filter_page_matches_its_baselines_at_two_places() {
    with_user("admin-1", async |f| {
        open(f, PAGE).await;
        let baselines = f.baselines().unwrap();
        f.matrix("filter", &baselines, async |f, width, _theme| {
            // This world has no live video, and the text about that comes with the first failure (#832).
            f.wait_for("document.getElementById('filter-mask-box').dataset.picture === 'lost'").await?;
            // Read from the DOM so a baseline blessed with the wrong layout cannot pass quietly.
            let layout = f
                .page()
                .evaluate("(() => { const w = innerWidth; const inside = (e) => { const r = e.getBoundingClientRect(); return r.left >= -0.5 && r.right <= w + 0.5; }; const tall = (e) => e.getBoundingClientRect().height >= 44; return { width: w, overflow: document.documentElement.scrollWidth > w, parts: [...document.querySelectorAll('.filter-part')].filter(inside).length, controls: [...document.querySelectorAll('#filter-switch, .filter-back a')].filter((e) => inside(e) && tall(e)).length }; })()")
                .await?;
            assert_eq!(
                layout,
                json!({ "width": width, "overflow": false, "parts": 4, "controls": 2 }),
                "the page at {width} px"
            );
            Ok(())
        })
        .await
        .unwrap();
        // The picture takes the window: what was learned and the counts lie below it.
        f.matrix("filter-learned", &baselines, async |f, _width, _theme| {
            let seen = f
                .page()
                .evaluate("(() => { document.getElementById('filter-progress').scrollIntoView({ block: 'start' }); return ['filter-progress', 'filter-counts'].map((id) => { const r = document.getElementById(id).getBoundingClientRect(); return r.top >= -0.5 && r.bottom <= innerHeight + 0.5; }); })()")
                .await?;
            assert_eq!(seen, json!([true, true]), "both are in the picture");
            Ok(())
        })
        .await
        .unwrap();
    })
    .await;
}
