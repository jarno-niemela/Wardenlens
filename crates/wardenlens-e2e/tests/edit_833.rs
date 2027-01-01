//! An admin edits the ignored areas on the filter page (task #833), through the real Leptos bundle in a real Chrome and the real
//! mask routes: with the mouse, a finger and the keyboard, every end of a save, and leaving with changes. Loopback only, an
//! ephemeral port, synthetic cameras. Every wait is a bounded condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click, focus, press_enter};
use serde_json::{Value, json};
use wardenlens_core::live::ClientClass;
use wardenlens_core::motion::{AreaMark, AreasEdit, Cell, CellSet, FilterSwitch, MaskError};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, NextWrite, SeededMask, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "/cameras/cam-a/filter";
const IS_OPEN: &str = "document.getElementById('filter-editor') !== null";
const IS_CLOSED: &str = "document.getElementById('filter-editor') === null";
const PLACE: &str = "document.getElementById('filter-editor-place').textContent";
const NOTE: &str = "document.getElementById('filter-editor-note').textContent";
const DIRTY: &str = "document.getElementById('filter-editor-note')?.dataset.dirty";
const FOCUSED: &str = "document.activeElement?.id";
const ASKS: &str = "document.getElementById('filter-leave')?.open";
const PATH: &str = "location.pathname";

fn cells(columns: std::ops::Range<u8>, rows: std::ops::Range<u8>) -> CellSet {
    rows.flat_map(|row| {
        columns
            .clone()
            .filter_map(move |column| Cell::new(column, row))
    })
    .collect()
}

/// A tree that was learned, a hedge and a door.
fn a_garden(mask: &mut SeededMask) {
    mask.learned_by_day = cells(2..7, 3..10);
    let hedge = (12..24).map(|column| (AreaMark::Added, column, 4));
    let door = (18..21).flat_map(|c| (12..18).map(move |r| (AreaMark::Locked, c, r)));
    let marks: Vec<_> = hedge.chain(door).collect();
    mask.edit(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
}

/// Somebody else stores these marks.
fn stored_elsewhere(f: &Fixture, marks: &[(AreaMark, u32, u32)]) {
    let edit = AreasEdit::new(marks.iter().copied(), FilterSwitch::On).unwrap();
    f.world().change_mask("cam-a", |m| m.edit(&edit)).unwrap();
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

/// Runs a statement whose value does not matter.
async fn act(f: &Fixture, script: &str) {
    eval(f, &format!("(() => {{ {script}; return true; }})()")).await;
}

async fn wait(f: &Fixture, condition: &str) {
    let is_so = f.wait_for(condition).await.is_ok();
    let page = "document.getElementById('filter-editor')?.textContent ?? document.body.textContent";
    assert!(is_so, "{condition}: {}", eval(f, page).await);
}

async fn open(f: &Fixture, path: &str) {
    f.open(path).await.unwrap();
    wait(f, &format!("{READY} === 'cameras'")).await;
}

/// Runs `body` signed in with this role, under the hang guard, with live video or without.
async fn run(role: Role, hub: Option<&LiveHub>, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user("user-1", role)
            .and_then(|w| w.with_camera_and_sub("cam-a", "Garden path"))
            .and_then(|w| w.with_mask("cam-a"))
            .unwrap();
        let ui = dist::load_default().unwrap();
        let f = match hub {
            Some(hub) => {
                Fixture::start_live(world, ui, hub.settings(ClientClass::Local).unwrap()).await
            }
            None => Fixture::start(world, ui).await,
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
            sign_in(f).await;
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// With a request of its own, so the page that is open does not notice.
async fn sign_in(f: &Fixture) {
    let login = json!({ "username": "user-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

/// By the login page.
async fn log_in(f: &Fixture) {
    wait(f, &format!("{READY} === 'login'")).await;
    for (id, value) in [("login-username", "user-1"), ("login-password", password())] {
        focus(f, &format!("#{id}")).await;
        let text = json!({ "text": value });
        f.page().send("Input.insertText", text).await.unwrap();
    }
    press_enter(&f.page()).await;
}

/// The filter page by its link, without loading the application anew, which would forget what it keeps.
async fn open_within(f: &Fixture) {
    press(f, "a[href=\"/cameras\"]").await;
    press(f, "[data-hook=\"camera-filter\"]").await;
}

/// The marks that the server has stored: added, removed, locked.
async fn stored(f: &Fixture) -> Value {
    f.page()
        .evaluate_awaited("fetch('/api/v1/cameras/cam-a/motion-mask').then((r) => r.json()).then((m) => [m.added, m.removed, m.locked])")
        .await
        .unwrap()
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

async fn begin(f: &Fixture) {
    press(f, "#filter-edit").await;
    wait(f, IS_OPEN).await;
    to_the_middle(f, "#filter-mask-surface").await;
}

/// The middle of a cell in the window. Without a picture the grid fills the box.
async fn middle(f: &Fixture, [column, row]: [u32; 2]) -> [f64; 2] {
    let at = eval(f, &format!("(() => {{ const b = document.getElementById('filter-mask-surface').getBoundingClientRect(); return [b.x + ({column} + 0.5) * b.width / 32, b.y + ({row} + 0.5) * b.height / 24]; }})()")).await;
    [0, 1].map(|n: usize| at.get(n).and_then(Value::as_f64).unwrap())
}

/// The left button goes down on the first cell, along the others, and up on the last one.
async fn drag(f: &Fixture, way: &[[u32; 2]]) {
    to_the_middle(f, "#filter-mask-surface").await;
    let mouse = async |kind: &str, [x, y]: [f64; 2]| {
        let params = json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 });
        f.page()
            .send("Input.dispatchMouseEvent", params)
            .await
            .unwrap();
    };
    let (Some(first), Some(last)) = (way.first(), way.last()) else {
        return;
    };
    mouse("mousePressed", middle(f, *first).await).await;
    for cell in way.iter().skip(1) {
        mouse("mouseMoved", middle(f, *cell).await).await;
    }
    mouse("mouseReleased", middle(f, *last).await).await;
}

async fn touch(f: &Fixture, way: &[[f64; 2]]) {
    for (n, [x, y]) in way.iter().enumerate() {
        let kind = if n == 0 { "touchStart" } else { "touchMove" };
        let params = json!({ "type": kind, "touchPoints": [{ "x": x, "y": y }] });
        f.page()
            .send("Input.dispatchTouchEvent", params)
            .await
            .unwrap();
    }
    let params = json!({ "type": "touchEnd", "touchPoints": [] });
    f.page()
        .send("Input.dispatchTouchEvent", params)
        .await
        .unwrap();
}

async fn key(f: &Fixture, key: &str, code: u32, with_shift: bool) {
    let modifiers = if with_shift { 8 } else { 0 };
    for kind in ["rawKeyDown", "keyUp"] {
        let params = json!({ "type": kind, "key": key, "code": if key == " " { "Space" } else { key }, "windowsVirtualKeyCode": code, "modifiers": modifiers });
        f.page()
            .send("Input.dispatchKeyEvent", params)
            .await
            .unwrap();
    }
}

/// Adds the square at column 1, row 2, and nothing else.
async fn add_one(f: &Fixture) {
    begin(f).await;
    drag(f, &[[0, 1]]).await;
    press(f, "[data-tool=\"added\"]").await;
    wait(f, &format!("{DIRTY} === 'true'")).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_mouse_selects_marks_undoes_and_saves() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        begin(f).await;
        wait(f, &format!("{FOCUSED} === 'filter-mask-surface'")).await;
        // The switch writes the same record, so it waits, and what is edited is always shown.
        assert_eq!(
            eval(f, "[document.getElementById('filter-switch').getAttribute('aria-disabled'), document.getElementById('filter-mask-switch')]").await,
            json!(["true", null])
        );
        press(f, "#filter-switch").await;
        drag(f, &[[2, 2], [5, 5], [3, 3]]).await;
        wait(f, &format!("{PLACE} === 'Column 4 of 32, row 4 of 24, at the top left: No area, selected. 4 squares selected.'")).await;
        press(f, "[data-tool=\"added\"]").await;
        wait(f, &format!("{NOTE} === '4 squares: swaying is ignored here. Not saved yet.'")).await;
        drag(f, &[[3, 3]]).await;
        press(f, "[data-tool=\"locked\"]").await;
        wait(f, &format!("{NOTE}.startsWith('1 square: always watched')")).await;
        assert_eq!(stored(f).await, json!([[], [], []]), "nothing before the save");
        press(f, "#filter-editor-undo").await;
        wait(f, &format!("{NOTE}.startsWith('One step undone')")).await;
        drag(f, &[[9, 9]]).await;
        press(f, "[data-tool=\"removed\"]").await;
        press(f, "#filter-editor-save").await;
        wait(f, IS_CLOSED).await;
        assert_eq!(
            stored(f).await,
            json!([[[2, 2], [3, 2], [2, 3], [3, 3]], [[9, 9]], []])
        );
        wait(f, &format!("{FOCUSED} === 'filter-edit' && document.querySelector('[data-hook=\"areas-saved\"]').textContent === 'Saved.'")).await;
        assert_eq!(eval(f, "document.getElementById('filter-switch').getAttribute('aria-checked')").await, "true");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_keyboard_alone_selects_marks_and_saves() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        focus(f, "#filter-edit").await;
        press_enter(&f.page()).await;
        wait(f, &format!("{IS_OPEN} && {FOCUSED} === 'filter-mask-surface'")).await;
        let before = eval(f, "scrollY").await;
        key(f, "Home", 36, false).await;
        for _ in 0..4 {
            key(f, "PageUp", 33, false).await;
        }
        key(f, "ArrowDown", 40, false).await;
        wait(f, &format!("{PLACE}.startsWith('Column 1 of 32, row 2 of 24, at the top left')")).await;
        assert_eq!(eval(f, "scrollY").await, before, "the keys move the frame, not the page");
        key(f, "ArrowRight", 39, true).await;
        key(f, "ArrowDown", 40, true).await;
        wait(f, &format!("{PLACE}.endsWith('4 squares selected.')")).await;
        key(f, "ArrowRight", 39, false).await;
        key(f, "ArrowRight", 39, false).await;
        key(f, " ", 32, false).await;
        wait(f, &format!("{PLACE}.endsWith('5 squares selected.')")).await;
        // The frame is seen: a light line on a dark one.
        assert_eq!(
            eval(f, "['.mask-frame', '.mask-frame-edge'].map((s) => { const p = document.querySelector(s); return [getComputedStyle(p).stroke, p.getBoundingClientRect().width > 5]; })").await,
            json!([["rgb(255, 255, 255)", true], ["rgb(0, 0, 0)", true]])
        );
        // With the Tab key from the picture to the first tool: each stop is a button with a name.
        let mut stops = 0;
        while eval(f, "document.activeElement.dataset.tool").await != "added" {
            key(f, "Tab", 9, false).await;
            stops += 1;
            assert!(stops < 12, "the tools are reached");
        }
        press_enter(&f.page()).await;
        wait(f, &format!("{DIRTY} === 'true'")).await;
        focus(f, "#filter-editor-save").await;
        press_enter(&f.page()).await;
        wait(f, &format!("{IS_CLOSED} && {FOCUSED} === 'filter-edit'")).await;
        assert_eq!(
            stored(f).await,
            json!([[[0, 1], [1, 1], [0, 2], [1, 2], [3, 2]], [], []])
        );
    })
    .await;
}

/// Ruling 3 at 360 px, where a cell is about 10 px wide: a tap brings the frame near, the arrows put it on the very cell.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_finger_hits_a_single_square_on_a_phone_and_the_page_still_scrolls() {
    run(Role::Admin, None, async |f| {
        f.set_view(360, Theme::Light).await.unwrap();
        open(f, PAGE).await;
        // Before "Edit areas" a finger on the picture scrolls.
        eval(f, "(() => { document.getElementById('filter-mask-box').scrollIntoView({ block: 'center' }); return true; })()").await;
        let scroll = "Math.round(scrollY)";
        let before = eval(f, scroll).await;
        let up = [[180.0, 420.0], [180.0, 380.0], [180.0, 340.0], [180.0, 300.0]];
        touch(f, &up).await;
        wait(f, &format!("{scroll} > {before}")).await;

        // The page glides on after the finger is gone. Nothing can be pressed meanwhile.
        eval(f, "(() => { window.__at = [-1, 0]; return true; })()").await;
        wait(f, "(() => { window.__at = window.__at[0] === scrollY ? [scrollY, window.__at[1] + 1] : [scrollY, 0]; return window.__at[1] >= 5; })()").await;

        // The button opens the editor by touch and by click.
        to_the_middle(f, "#filter-edit").await;
        let (x, y) = common::centre(&f.page(), "#filter-edit").await;
        touch(f, &[[x, y]]).await;
        wait(f, IS_OPEN).await;
        press(f, "#filter-editor-close").await;
        wait(f, IS_CLOSED).await;
        begin(f).await;
        let before = eval(f, scroll).await;
        touch(f, &[middle(f, [8, 20]).await]).await;
        wait(f, &format!("{PLACE} === 'Column 9 of 32, row 21 of 24, at the bottom left: No area. Nothing is selected.'")).await;
        for (selector, times) in [("[data-step=\"right\"]", 2), ("[data-step=\"up\"]", 1), ("[data-step=\"toggle\"]", 1)] {
            for _ in 0..times {
                let (x, y) = common::centre(&f.page(), selector).await;
                touch(f, &[[x, y]]).await;
            }
        }
        wait(f, &format!("{PLACE} === 'Column 11 of 32, row 20 of 24, at the bottom left: No area, selected. 1 square selected.'")).await;
        // A drag selects, and the page stays.
        let [from, by, to] = [middle(f, [20, 20]).await, middle(f, [20, 10]).await, middle(f, [21, 2]).await];
        touch(f, &[from, by, to]).await;
        wait(f, &format!("{PLACE}.endsWith('39 squares selected.')")).await;
        assert_eq!(eval(f, scroll).await, before, "the picture takes the touch");
        let small = "[...document.querySelectorAll('#filter-editor button')].map((b) => [b.textContent, b.getBoundingClientRect()]).filter(([, b]) => b.width < 44 || b.height < 44 || b.left < 0 || b.right > innerWidth).map(([name]) => name)";
        assert_eq!(eval(f, small).await, json!([]), "each button is large enough for a finger");
        assert_eq!(eval(f, "document.querySelectorAll('#filter-editor button').length").await, 14);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_viewer_sees_the_areas_and_no_controls() {
    run(Role::Viewer, None, async |f| {
        f.world().change_mask("cam-a", a_garden).unwrap();
        open(f, PAGE).await;
        wait(f, "document.getElementById('filter-mask-grid') !== null").await;
        assert_eq!(
            eval(f, "['filter-edit', 'filter-editor', 'filter-mask-surface'].map((id) => document.getElementById(id))").await,
            json!([null, null, null])
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_failed_save_keeps_the_changes() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        add_one(f).await;
        f.world().change_mask("cam-a", |m| m.next_write = Some(NextWrite::Fails(MaskError::Unavailable))).unwrap();
        press(f, "#filter-editor-save").await;
        wait(f, &format!("{NOTE}.startsWith('Not saved: ') && {NOTE}.endsWith('Your changes are still here.')")).await;
        assert_eq!(eval(f, DIRTY).await, "true");
        assert_eq!(stored(f).await, json!([[], [], []]));
        press(f, "#filter-editor-save").await;
        wait(f, IS_CLOSED).await;
        assert_eq!(stored(f).await, json!([[[0, 1]], [], []]));
    })
    .await;
}

/// Rulings 5: nothing is overwritten without the word of the user.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_conflict_offers_the_newer_areas_or_to_go_on() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        for (answer, kept) in [("newer", false), ("go-on", true)] {
            stored_elsewhere(f, &[]);
            open(f, PAGE).await;
            add_one(f).await;
            stored_elsewhere(f, &[(AreaMark::Locked, 30, 20)]);
            press(f, "#filter-editor-save").await;
            wait(f, "document.getElementById('filter-editor-newer') !== null").await;
            assert_eq!(stored(f).await, json!([[], [], [[30, 20]]]), "{answer}");
            assert_eq!(eval(f, "document.getElementById('filter-editor-save').getAttribute('aria-disabled')").await, "true");
            press(f, &format!("#filter-editor-{answer}")).await;
            wait(f, &format!("document.getElementById('filter-editor-newer') === null && {FOCUSED} === 'filter-mask-surface' && {DIRTY} === '{kept}'")).await;
            assert_eq!(stored(f).await, json!([[], [], [[30, 20]]]), "{answer}: not before the save");
            if kept {
                press(f, "#filter-editor-save").await;
                wait(f, IS_CLOSED).await;
                assert_eq!(stored(f).await, json!([[[0, 1]], [], [[30, 20]]]), "both");
            }
        }
    })
    .await;
}

/// Ruling 6. The page looks again by itself; until then nothing is claimed and nothing can be changed.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_save_without_an_answer_is_read_again_and_compared() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        add_one(f).await;
        f.world().change_mask("cam-a", |m| m.next_write = Some(NextWrite::HasNoResult)).unwrap();
        press(f, "#filter-editor-save").await;
        wait(f, &format!("{NOTE}.startsWith('The server has not said yet')")).await;
        let disabled = "['filter-editor-save', 'filter-editor-close', 'filter-editor-undo'].map((id) => document.getElementById(id).getAttribute('aria-disabled'))";
        assert_eq!(eval(f, disabled).await, json!(["true", "true", "true"]));
        f.world().change_mask("cam-a", |m| m.end_write(true)).unwrap();
        wait(f, &format!("{IS_CLOSED} && document.querySelector('[data-hook=\"areas-saved\"]').textContent === 'Saved.'")).await;
        assert_eq!(stored(f).await, json!([[[0, 1]], [], []]));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_quarter_of_the_picture_is_warned_of_before_the_save() {
    run(Role::Admin, None, async |f| {
        const WARNS: &str = "!document.getElementById('filter-editor-warning').hidden";
        open(f, PAGE).await;
        begin(f).await;
        drag(f, &[[0, 0], [14, 10]]).await;
        press(f, "[data-tool=\"added\"]").await;
        wait(f, &format!("{DIRTY} === 'true'")).await;
        assert_eq!(eval(f, WARNS).await, false, "a quarter is allowed");
        drag(f, &[[0, 12]]).await;
        press(f, "[data-tool=\"added\"]").await;
        wait(f, WARNS).await;
        let text = eval(f, "document.getElementById('filter-editor-warning').textContent").await;
        assert!(text.as_str().unwrap().contains("more than a quarter of the picture"), "{text}");
        assert_eq!(eval(f, "document.getElementById('filter-editor-save').getAttribute('aria-describedby')").await, "filter-editor-warning");
        press(f, "#filter-editor-save").await;
        wait(f, &format!("{IS_CLOSED} && document.getElementById('filter-state').dataset.state === 'too_large'")).await;
    })
    .await;
}

/// Ruling 7: links, the browser's back button, signing out, reload. Without changes nothing asks.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn leaving_with_changes_asks_first() {
    const UNLOAD: &str = "(() => { const e = new Event('beforeunload', { cancelable: true }); dispatchEvent(e); return e.defaultPrevented; })()";
    run(Role::Admin, None, async |f| {
        let stay = async |why: &str| {
            wait(f, &format!("{ASKS} === true /* {why} */")).await;
            assert_eq!(
                eval(f, &format!("[{PATH}, {FOCUSED}]")).await,
                json!([PAGE, "filter-leave-stay"]),
                "{why}"
            );
            click(&f.page(), f.browser().layers(), "#filter-leave-stay").await;
            wait(f, &format!("{ASKS} === false")).await;
            assert_eq!(
                eval(f, &format!("[{PATH}, {DIRTY}]")).await,
                json!([PAGE, "true"]),
                "{why}"
            );
        };
        open(f, "/cameras").await;
        press(f, "[data-hook=\"camera-filter\"]").await;
        wait(f, "document.getElementById('filter-edit') !== null").await;
        begin(f).await;
        drag(f, &[[0, 1]]).await;
        assert_eq!(eval(f, UNLOAD).await, false, "a selection is no change");
        press(f, "[data-tool=\"added\"]").await;
        wait(f, &format!("{DIRTY} === 'true'")).await;
        assert_eq!(eval(f, UNLOAD).await, true);

        press(f, ".filter-back a").await;
        stay("a link").await;
        for step in ["back", "back again"] {
            act(f, "history.back()").await;
            stay(step).await;
        }
        act(f, "document.getElementById('logout-button').click()").await;
        stay("sign out").await;
        // A link within the page leaves nothing.
        act(f, "document.querySelector('a[href=\"#main\"]').click()").await;
        assert_eq!(eval(f, ASKS).await, false);
        wait(f, "location.hash === '#main'").await;
        act(f, "history.back()").await;
        wait(f, "location.hash === ''").await;
        assert_eq!(
            eval(f, &format!("[{PATH}, {ASKS}, {DIRTY}]")).await,
            json!([PAGE, false, "true"])
        );

        act(f, "history.back()").await;
        wait(f, &format!("{ASKS} === true")).await;
        click(&f.page(), f.browser().layers(), "#filter-leave-go").await;
        wait(
            f,
            &format!(
                "{PATH} === '/cameras' && document.querySelectorAll('.camera-card').length === 1"
            ),
        )
        .await;
        // The changes are gone, and so is the question.
        press(f, "[data-hook=\"camera-filter\"]").await;
        wait(
            f,
            &format!("document.getElementById('filter-edit') !== null && {IS_CLOSED}"),
        )
        .await;
        add_one(f).await;
        press(f, ".filter-back a").await;
        wait(f, &format!("{ASKS} === true")).await;
        click(&f.page(), f.browser().layers(), "#filter-leave-go").await;
        wait(f, &format!("{PATH} === '/cameras'")).await;
        press(f, "[data-hook=\"camera-filter\"]").await;
        wait(f, "document.getElementById('filter-edit') !== null").await;
        begin(f).await;
        press(f, "#filter-editor-close").await;
        wait(f, &format!("{IS_CLOSED} && {FOCUSED} === 'filter-edit'")).await;
        press(f, ".filter-back a").await;
        wait(f, &format!("{PATH} === '/cameras'")).await;
        assert_eq!(stored(f).await, json!([[], [], []]));
    })
    .await;
}

/// A second finger is no second corner, and the right button opens the menu of the browser.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_second_finger_and_the_right_button_select_nothing() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        begin(f).await;
        let [[x, y], [x2, y2]] = [middle(f, [3, 3]).await, middle(f, [20, 15]).await];
        for kind in ["mousePressed", "mouseReleased"] {
            let params = json!({ "type": kind, "x": x2, "y": y2, "button": "right", "buttons": 2, "clickCount": 1 });
            f.page().send("Input.dispatchMouseEvent", params).await.unwrap();
        }
        let first = json!({ "x": x, "y": y, "id": 1 });
        for (kind, points) in [
            ("touchStart", json!([first])),
            ("touchStart", json!([first, { "x": x2, "y": y2, "id": 2 }])),
            ("touchMove", json!([first, { "x": x2 + 40.0, "y": y2 + 40.0, "id": 2 }])),
            ("touchEnd", json!([])),
        ] {
            let params = json!({ "type": kind, "touchPoints": points });
            f.page().send("Input.dispatchTouchEvent", params).await.unwrap();
        }
        wait(f, &format!("{PLACE}.startsWith('Column 4 of 32, row 4 of 24')")).await;
        let place = eval(f, PLACE).await;
        assert!(place.as_str().unwrap().ends_with("Nothing is selected."), "{place}");
    })
    .await;
}

/// The answer was to go, but the page stays: the next way out asks again.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn after_a_sign_out_that_failed_leaving_asks_again() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        add_one(f).await;
        act(f, "window.__real = window.fetch; window.fetch = () => Promise.reject(new TypeError('no network'))").await;
        act(f, "document.getElementById('logout-button').click()").await;
        wait(f, &format!("{ASKS} === true")).await;
        press(f, "#filter-leave-go").await;
        wait(f, "document.getElementById('logout-error') !== null").await;
        act(f, "window.fetch = window.__real").await;
        press(f, ".filter-back a").await;
        wait(f, &format!("{ASKS} === true && {PATH} === '{PAGE}' && {DIRTY} === 'true'")).await;
    })
    .await;
}

/// Found in review: the keys select, then the mouse passes over the picture on its way to the buttons, with no button down.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_mouse_that_only_passes_by_selects_nothing() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        begin(f).await;
        drag(f, &[[4, 4]]).await;
        key(f, "ArrowRight", 39, true).await;
        let chosen = "Column 6 of 32, row 5 of 24, at the top left: No area, selected. 2 squares selected.";
        wait(f, &format!("{PLACE} === '{chosen}'")).await;
        act(f, "window.__moves = 0; document.getElementById('filter-mask-surface').addEventListener('pointermove', () => window.__moves++)").await;
        for cell in [[8, 8], [12, 16], [14, 22]] {
            let [x, y] = middle(f, cell).await;
            let params = json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0 });
            f.page().send("Input.dispatchMouseEvent", params).await.unwrap();
        }
        wait(f, "window.__moves >= 3").await;
        assert_eq!(eval(f, PLACE).await, chosen);
        // A button that was let go outside the window is up when the mouse comes back.
        let [x, y] = middle(f, [20, 4]).await;
        let down = json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 });
        f.page().send("Input.dispatchMouseEvent", down).await.unwrap();
        for buttons in [0, 1] {
            let [x, y] = middle(f, [24, 8]).await;
            act(f, &format!("document.getElementById('filter-mask-surface').dispatchEvent(new PointerEvent('pointermove', {{ isPrimary: true, buttons: {buttons}, clientX: {x}, clientY: {y} }}))")).await;
        }
        wait(f, &format!("{PLACE} === 'Column 21 of 32, row 5 of 24, at the top: No area, selected. 3 squares selected.'")).await;
    })
    .await;
}

/// Another view of the camera, after a restart of the service that the page did not notice.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn changes_for_an_earlier_view_of_the_camera_cannot_be_saved() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        add_one(f).await;
        f.world().change_mask("cam-a", |m| m.view = 2).unwrap();
        press(f, "#filter-editor-save").await;
        wait(f, &format!("{NOTE}.startsWith('This camera shows another view')")).await;
        assert_eq!(
            eval(f, "['filter-editor-newer', 'filter-editor-go-on'].map((id) => document.getElementById(id) !== null)").await,
            json!([true, false])
        );
        assert_eq!(eval(f, "document.getElementById('filter-editor-newer').closest('[role=group]').getAttribute('aria-label')").await, "Another view of the camera");
        assert_eq!(eval(f, "document.getElementById('filter-editor-save').getAttribute('aria-disabled')").await, "true");
        press(f, "#filter-editor-newer").await;
        wait(f, &format!("{DIRTY} === 'false' && {FOCUSED} === 'filter-mask-surface'")).await;
        assert_eq!(stored(f).await, json!([[], [], []]));
    })
    .await;
}

/// The answer was to go, but the sign-out failed, and later the sign-in ends: the changes are kept as if nobody had answered.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn changes_outlive_a_sign_in_that_ended_after_a_failed_sign_out() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        add_one(f).await;
        act(f, "window.__real = window.fetch; window.fetch = () => Promise.reject(new TypeError('no network'))").await;
        act(f, "document.getElementById('logout-button').click()").await;
        wait(f, &format!("{ASKS} === true")).await;
        press(f, "#filter-leave-go").await;
        wait(f, "document.getElementById('logout-error') !== null").await;
        act(f, "window.fetch = window.__real").await;
        f.world().end_sessions();
        press(f, "#filter-editor-save").await;
        log_in(f).await;
        wait(f, &format!("{PATH} === '{PAGE}' && {DIRTY} === 'true'")).await;
    })
    .await;
}

/// After a sign-out that worked they are gone, and who is no admin any more does not get them back.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn kept_changes_come_back_only_to_who_may_save_them() {
    run(Role::Admin, None, async |f| {
        const SEEN: &str = "document.getElementById('filter-mask-grid') !== null";
        f.world().change_mask("cam-a", a_garden).unwrap();
        open(f, PAGE).await;
        add_one(f).await;
        act(f, "document.getElementById('logout-button').click()").await;
        wait(f, &format!("{ASKS} === true")).await;
        press(f, "#filter-leave-go").await;
        log_in(f).await;
        open_within(f).await;
        wait(f, &format!("{SEEN} && document.getElementById('filter-edit') !== null")).await;
        assert_eq!(eval(f, IS_CLOSED).await, true, "the user has given them up");

        add_one(f).await;
        f.world().set_role("user-1", Role::Viewer).unwrap();
        f.world().end_sessions();
        press(f, "#filter-editor-save").await;
        log_in(f).await;
        wait(f, &format!("{PATH} === '{PAGE}' && {SEEN}")).await;
        assert_eq!(
            eval(f, "['filter-edit', 'filter-editor', 'filter-mask-surface'].map((id) => document.getElementById(id))").await,
            json!([null, null, null])
        );
        press(f, ".filter-back a").await;
        wait(f, &format!("{PATH} === '/cameras'")).await;
    })
    .await;
}

/// Nothing can be asked then. The same user finds the changes again after signing in.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn changes_outlive_a_sign_in_that_ended() {
    run(Role::Admin, None, async |f| {
        open(f, PAGE).await;
        add_one(f).await;
        f.world().end_sessions();
        press(f, "#filter-editor-save").await;
        log_in(f).await;
        wait(f, &format!("{PATH} === '{PAGE}' && {DIRTY} === 'true'")).await;
        // The save may have reached the server, as far as the page knows: it looks.
        wait(f, "document.getElementById('filter-editor-save').getAttribute('aria-disabled') === 'false'").await;
        assert_eq!(stored(f).await, json!([[], [], []]));
        press(f, "#filter-editor-save").await;
        wait(f, IS_CLOSED).await;
        assert_eq!(stored(f).await, json!([[[0, 1]], [], []]));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_editor_matches_its_ten_baselines() {
    let hub = LiveHub::endless().unwrap();
    run(Role::Admin, Some(&hub), async |f| {
        const SHOWN: &str = "document.getElementById('filter-mask-box')?.dataset.picture === 'shown'";
        f.world().change_mask("cam-a", a_garden).unwrap();
        f.set_view(1280, Theme::Light).await.unwrap();
        open(f, PAGE).await;
        wait(f, SHOWN).await;
        begin(f).await;
        drag(f, &[[0, 21], [31, 23]]).await;
        press(f, "[data-tool=\"not_watched\"]").await;
        drag(f, &[[24, 14], [28, 20]]).await;
        press(f, "[data-tool=\"added\"]").await;
        drag(f, &[[8, 14], [13, 18]]).await;
        wait(f, &format!("{DIRTY} === 'true' && {PLACE}.endsWith('30 squares selected.')")).await;
        let baselines = f.baselines().unwrap();
        f.matrix("filter-edit", &baselines, async |f, width, _theme| {
            f.wait_for(SHOWN).await?;
            f.page().evaluate("(() => { document.getElementById('filter-mask-box').scrollIntoView({ block: 'start' }); return true; })()").await?;
            let layout = f
                .page()
                .evaluate("({ width: innerWidth, overflow: document.documentElement.scrollWidth > innerWidth, buttons: [...document.querySelectorAll('#filter-editor button')].every((b) => { const r = b.getBoundingClientRect(); return r.height >= 44 && r.width >= 44 && r.left >= 0 && r.right <= innerWidth; }) })")
                .await?;
            assert_eq!(layout, json!({ "width": width, "overflow": false, "buttons": true }), "{width} px");
            Ok(())
        })
        .await
        .unwrap();
    })
    .await;
}
