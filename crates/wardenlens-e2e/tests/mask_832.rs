//! The ignored areas over the live picture on the filter page (task #832), through the real Leptos bundle in a real Chrome, the
//! real mask and live routes, and a fake hub that serves the synthetic H.264 fixture (320x180). Loopback only, an ephemeral port,
//! synthetic cameras. Every wait is a bounded condition on the page or on the hub.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, click, focus, press_enter};
use serde_json::{Value, json};
use wardenlens_core::live::{ClientClass, Stream};
use wardenlens_core::motion::{
    AreaMark, AreasEdit, Cell, CellSet, FilterSwitch, Mode, NotAnalysed,
};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, SeededMask, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PICTURE: &str = "document.getElementById('filter-mask-box')?.dataset.picture";
const HUB_WAIT: Duration = Duration::from_secs(20);
const PAGE: &str = "/cameras/cam-a/filter";

fn cells(columns: std::ops::Range<u8>, rows: std::ops::Range<u8>) -> CellSet {
    rows.flat_map(|row| {
        columns
            .clone()
            .filter_map(move |column| Cell::new(column, row))
    })
    .collect()
}

/// One cell of each kind, in the corners and in the middle, so that the outline of each path is that of its cell.
fn one_of_each(mask: &mut SeededMask) {
    mask.learned_by_day = cells(0..1, 0..1);
    mask.learned_in_infrared = cells(20..23, 18..20);
    let marks = [
        (AreaMark::Added, 13, 10),
        (AreaMark::Removed, 0, 23),
        (AreaMark::Locked, 31, 23),
    ];
    mask.edit(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
}

/// A tree at the left, a road that the user has added, a door that is locked.
fn a_garden(mask: &mut SeededMask) {
    mask.learned_by_day = cells(2..7, 3..10);
    let road = (12..24).map(|column| (AreaMark::Added, column, 4));
    let door = (18..21).flat_map(|c| (12..18).map(move |r| (AreaMark::Locked, c, r)));
    let lawn = (4..7).map(|column| (AreaMark::Removed, column, 9));
    let marks: Vec<_> = road.chain(door).chain(lawn).collect();
    mask.edit(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
}

fn world() -> World {
    let world = World::new()
        .with_user("viewer-1", Role::Viewer)
        .and_then(|w| w.with_camera_and_sub("cam-a", "Garden path"))
        .and_then(|w| w.with_camera("cam-b", "Garage"))
        .and_then(|w| w.with_mask("cam-a"))
        .and_then(|w| w.with_mask("cam-b"))
        .unwrap();
    world.change_mask("cam-a", one_of_each).unwrap();
    world
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn wait(f: &Fixture, condition: &str) {
    f.wait_for(condition).await.unwrap();
}

async fn open(f: &Fixture, path: &str) {
    f.open(path).await.unwrap();
    wait(f, &format!("{READY} === 'cameras'")).await;
}

/// What a page without a picture would say goes on until one is there.
async fn picture(f: &Fixture, is: &str) {
    wait(f, &format!("{PICTURE} === '{is}'")).await;
}

/// Runs `body` signed in as a viewer, under the hang guard, with live video or without.
async fn run(hub: Option<&LiveHub>, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let ui = dist::load_default().unwrap();
        let f = match hub {
            Some(hub) => Fixture::start_live(world(), ui, hub.settings(ClientClass::Local).unwrap()).await,
            None => Fixture::start(world(), ui).await,
        }
        .unwrap();
        f.run(async |f| {
            f.page()
                .send("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))
                .await
                .unwrap();
            f.open("/login").await.unwrap();
            wait(f, &format!("{READY} === 'login'")).await;
            let login = json!({ "username": "viewer-1", "password": password() }).to_string();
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

/// Waits until `open` streams of cam-a (sub) and cam-b (main) are open at the hub: the requests themselves, not what the page
/// says of them.
async fn streams(hub: &LiveHub, what: &str, open: [usize; 2]) {
    hub.wait_until(what, HUB_WAIT, |s| {
        [
            s.open_of("cam-a", Stream::Sub),
            s.open_of("cam-b", Stream::Main),
        ] == open
    })
    .await
    .unwrap();
}

/// How far each path is from where its cell has to be, worked out from the box and the video alone: the largest distance of an
/// edge in pixels, and whether there are bars at the sides and above.
const DISTANCES: &str = r"(() => {
  const box = document.getElementById('filter-mask-box').getBoundingClientRect();
  const video = document.querySelector('.mask-video');
  const scale = Math.min(box.width / video.videoWidth, box.height / video.videoHeight);
  const [w, h] = [video.videoWidth * scale, video.videoHeight * scale];
  const [x, y] = [box.x + (box.width - w) / 2, box.y + (box.height - h) / 2];
  const cells = { learned: [0, 0], added: [13, 10], removed: [0, 23], locked: [31, 23] };
  const far = Object.entries(cells).map(([kind, [c, r]]) => {
    const is = document.querySelector(`#filter-mask-grid path[data-kind='${kind}']`).getBoundingClientRect();
    const want = [x + c * w / 32, y + r * h / 24, x + (c + 1) * w / 32, y + (r + 1) * h / 24];
    return Math.max(...[is.left, is.top, is.right, is.bottom].map((edge, n) => Math.abs(edge - want[n])));
  });
  return { far: Math.max(...far), sides: box.width - w > 20, above: box.height - h > 20, width: box.width };
})()";

/// Criterion 1: at a phone's and a desktop's width, without bars, with bars at the sides and with bars above and below.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_cells_lie_at_their_place_of_the_picture_with_and_without_bars() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        open(f, PAGE).await;
        picture(f, "shown").await;
        for width in [360, 1280] {
            f.set_view(width, Theme::Light).await.unwrap();
            for (shape, sides, above) in [("16 / 9", false, false), ("3 / 1", true, false), ("1 / 1", false, true)] {
                eval(f, &format!("(() => {{ document.getElementById('filter-mask-box').style.aspectRatio = '{shape}'; return true; }})()")).await;
                // The grid follows the box at the next frame.
                let near = format!("(() => {{ const d = {DISTANCES}; return d.far <= 1.5 && d.sides === {sides} && d.above === {above}; }})()");
                let is_near = f.wait_for(&near).await.is_ok();
                assert!(is_near, "{shape} at {width} px: {}", eval(f, DISTANCES).await);
            }
        }
    })
    .await;
}

/// Criterion 2 and ruling 4: patterns of different shape, a legend, and a summary that does not list cells.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_kinds_have_their_own_patterns_and_the_words_tell_size_and_place() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        open(f, PAGE).await;
        let kinds = json!(["learned", "around", "added", "removed", "locked"]);
        assert_eq!(
            eval(f, "[...document.querySelectorAll('.mask-legend li')].map((li) => li.dataset.kind)").await,
            kinds
        );
        let shapes = eval(f, "new Set([...document.querySelectorAll('#filter-mask .mask-pattern')].map((p) => p.querySelector('.mask-line').getAttribute('d'))).size").await;
        assert_eq!(shapes, 6, "each kind has lines of its own");
        let filled = eval(f, "[...document.querySelectorAll('#filter-mask-grid path')].map((p) => [p.dataset.kind, document.querySelector(p.getAttribute('fill').slice(4, -1))?.dataset.kind, p.getAttribute('d').length > 0])").await;
        let mut expected: Vec<_> = kinds.as_array().unwrap().iter().map(|k| json!([k, k, true])).collect();
        // There are none of these here.
        expected.insert(0, json!(["not_watched", "not_watched", false]));
        assert_eq!(filled, json!(expected), "each path is filled with the pattern of its kind");
        let summary = eval(f, "[...document.querySelectorAll('.mask-summary li')].map((li) => li.textContent)").await;
        assert_eq!(
            summary,
            json!([
                "By day: the ignored areas cover about 2 % of the picture, in the middle and at the top left.",
                "In infrared, at night: the ignored areas cover about 4 % of the picture, at the bottom, in the middle and at the bottom right."
            ])
        );
        assert_eq!(
            eval(f, "[...document.querySelectorAll('#filter-mask svg')].every((s) => s.getAttribute('aria-hidden') === 'true')").await,
            true
        );
        // The mask leaves the picture to be seen: nothing over it is opaque.
        assert_eq!(
            eval(f, "[...document.querySelectorAll('.mask-pattern rect')].every((r) => Number(getComputedStyle(r).fillOpacity) < 0.2)").await,
            true
        );
    })
    .await;
}

const TEXT: &str = "document.getElementById('filter-mask').textContent";

/// Criterion 3: each state has its text, and what is known is still drawn.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn every_state_has_its_text_and_the_grid_needs_no_picture() {
    type Change = fn(&mut SeededMask);
    let rows: [(&str, Change, &str, bool); 7] = [
        (
            "no mask yet",
            |m| {
                (m.learned_by_day, m.learned_in_infrared) =
                    (CellSet::default(), CellSet::default());
            },
            "There are no areas yet",
            true,
        ),
        ("learning", |_| {}, "Nothing is ignored at the moment", true),
        (
            "infrared",
            |m| (m.learned_in_infrared, m.mode) = (cells(3..6, 3..6), Some(Mode::Infrared)),
            "learned in infrared is shown",
            true,
        ),
        (
            "not analysed",
            |m| m.not_analysed = Some(NotAnalysed::DecoderMissing),
            "because the video is not being checked",
            true,
        ),
        (
            "too large",
            |m| (m.not_analysed, m.learned_in_infrared) = (None, cells(0..20, 0..12)),
            "more than a quarter",
            true,
        ),
        (
            "off",
            |m| m.edit(&AreasEdit::new([], FilterSwitch::Off).unwrap()),
            "the filter is switched off",
            true,
        ),
        (
            "loading",
            |m| m.is_loading = true,
            "still finding out which areas",
            false,
        ),
    ];
    // No live video at all.
    run(None, async |f| {
        open(f, PAGE).await;
        picture(f, "lost").await;
        wait(f, &format!("{TEXT}.includes('no live picture of this camera just now')")).await;
        let drawn = "(document.querySelector('#filter-mask-grid path[data-kind=\"locked\"]')?.getBoundingClientRect().width ?? 0) > 1";
        assert_eq!(eval(f, drawn).await, true, "the grid without a picture");
        f.world().change_mask("cam-a", |m| m.edit(&AreasEdit::new([], FilterSwitch::On).unwrap())).unwrap();
        for (name, change, text, has_grid) in rows {
            f.world().change_mask("cam-a", change).unwrap();
            open(f, PAGE).await;
            let shown = eval(f, TEXT).await;
            assert!(shown.as_str().unwrap().contains(text), "{name}: {shown}");
            let grid = eval(f, "[document.getElementById('filter-mask-grid') !== null, document.getElementById('filter-mask-switch') !== null]").await;
            assert_eq!(grid, json!([has_grid, has_grid]), "{name}");
        }
        assert_eq!(eval(f, "document.getElementById('filter-state').dataset.state").await, "loading");
    })
    .await;
}

/// Ruling 3: a server that speaks of another grid.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_grid_of_another_size_is_told_and_not_drawn() {
    run(None, async |f| {
        f.page()
            .send(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": "(() => { const real = window.fetch.bind(window); window.fetch = async (...a) => { const r = await real(...a); if (!r.url.endsWith('/motion-mask')) return r; const mask = await r.json(); mask.columns = 64; return new Response(JSON.stringify(mask), { status: r.status, headers: r.headers }); }; })();" }),
            )
            .await
            .unwrap();
        open(f, PAGE).await;
        wait(f, &format!("{TEXT}.includes('The areas cannot be shown')")).await;
        assert_eq!(
            eval(f, "[document.getElementById('filter-mask-grid'), document.querySelector('.mask-legend')]").await,
            json!([null, null])
        );
        assert_eq!(eval(f, "document.getElementById('filter-state').dataset.state").await, "active", "the rest of the page works");
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn one_switch_takes_the_areas_off_the_picture_and_puts_them_back() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        const IS_ON: &str = "[document.getElementById('filter-mask-switch').getAttribute('aria-checked'), document.getElementById('filter-mask-grid') !== null]";
        let is = |on: bool| format!("JSON.stringify({IS_ON}) === '[\"{on}\",{on}]'");
        open(f, PAGE).await;
        picture(f, "shown").await;
        f.set_view(1280, Theme::Light).await.unwrap();
        wait(f, &is(true)).await;
        eval(f, "(() => { document.getElementById('filter-mask-switch').scrollIntoView({ block: 'center' }); return true; })()").await;
        click(&f.page(), f.browser().layers(), "#filter-mask-switch").await;
        wait(f, &is(false)).await;
        // The words and the picture stay.
        assert_eq!(eval(f, &format!("[document.querySelectorAll('.mask-legend li').length, {PICTURE}]")).await, json!([5, "shown"]));
        focus(f, "#filter-mask-switch").await;
        press_enter(&f.page()).await;
        wait(f, &is(true)).await;
        assert_eq!(hub.snapshot().asked("cam-a", Stream::Sub), 1, "one request for all of it");
    })
    .await;
}

/// Criterion 4 and ruling 6, seen from the server: the request ends.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn leaving_the_page_another_camera_and_a_hidden_page_end_the_live_request() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        let set = |state: &str| format!("(() => {{ Object.defineProperty(document, 'visibilityState', {{ configurable: true, get: () => '{state}' }}); document.dispatchEvent(new Event('visibilitychange')); return true; }})()");
        let filter_of = |id: &str| format!("li[data-camera-id=\"{id}\"] [data-hook=\"camera-filter\"]");
        let page = f.page();
        let layers = f.browser().layers();
        open(f, "/cameras").await;
        f.set_view(1280, Theme::Light).await.unwrap();
        streams(&hub, "nothing yet", [0, 0]).await;

        click(&page, layers, &filter_of("cam-a")).await;
        streams(&hub, "the picture of cam-a", [1, 0]).await;
        picture(f, "shown").await;
        eval(f, &set("hidden")).await;
        streams(&hub, "a hidden page", [0, 0]).await;
        eval(f, &set("visible")).await;
        streams(&hub, "the page is shown again", [1, 0]).await;

        click(&page, layers, ".filter-back a").await;
        streams(&hub, "the page was left", [0, 0]).await;

        // From one camera straight to another: two steps back in the history.
        wait(f, "document.querySelectorAll('.camera-card').length === 2").await;
        click(&page, layers, &filter_of("cam-b")).await;
        streams(&hub, "the main stream of cam-b, which has no other", [0, 1]).await;
        eval(f, "(() => { history.go(-2); return true; })()").await;
        wait(f, "document.getElementById('filter-page')?.dataset.cameraId === 'cam-a'").await;
        streams(&hub, "another camera", [1, 0]).await;
        assert_eq!(hub.snapshot().asked("cam-b", Stream::Main), 1);
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_areas_over_the_picture_match_their_ten_baselines() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        f.world().change_mask("cam-a", a_garden).unwrap();
        open(f, PAGE).await;
        picture(f, "shown").await;
        let baselines = f.baselines().unwrap();
        f.matrix("filter-mask", &baselines, async |f, width, _theme| {
            f.wait_for(&format!("{PICTURE} === 'shown' && document.querySelector('.mask-video').videoWidth === 320")).await?;
            // The window is not high enough for all of it: the shot is of the picture and the legend.
            f.page().evaluate("(() => { document.getElementById('filter-mask-box').scrollIntoView({ block: 'center' }); return true; })()").await?;
            // Read from the DOM so a baseline blessed with the wrong layout cannot pass quietly.
            let layout = f
                .page()
                .evaluate("(() => { const b = document.getElementById('filter-mask-box').getBoundingClientRect(); return { width: innerWidth, overflow: document.documentElement.scrollWidth > innerWidth, inside: b.left >= 0 && b.right <= innerWidth, shape: Math.abs(b.width * 9 / 16 - b.height) < 1, tall: document.getElementById('filter-mask-switch').getBoundingClientRect().height >= 44, kinds: document.querySelectorAll('.mask-legend li').length }; })()")
                .await?;
            assert_eq!(
                layout,
                json!({ "width": width, "overflow": false, "inside": true, "shape": true, "tall": true, "kinds": 5 }),
                "the page at {width} px"
            );
            Ok(())
        })
        .await
        .unwrap();
    })
    .await;
}

/// A still picture in place of the video, which the harness blacks out: bright and dark, with lines and small things, so that
/// one can see what lies under a cell.
const STILL: &str = r"(() => {
  const c = document.createElement('canvas');
  [c.width, c.height] = [1280, 720];
  const g = c.getContext('2d');
  const fill = (colour, x, y, w, h) => { g.fillStyle = colour; g.fillRect(x, y, w, h); };
  fill('#cfe6ff', 0, 0, 1280, 260);
  fill('#8fbf6a', 0, 260, 1280, 460);
  for (let y = 260; y < 720; y += 20) for (let x = (y / 20) % 2 * 20; x < 1280; x += 40) fill('#7aa957', x, y, 20, 20);
  fill('#b9b4aa', 440, 90, 560, 110);
  for (let x = 440; x < 1000; x += 40) fill('#ffffff', x, 140, 20, 8);
  fill('#6b4a2b', 160, 200, 40, 120);
  for (let y = 80; y < 260; y += 12) for (let x = 80; x < 280; x += 12) fill((x + y) % 24 ? '#2f6b2f' : '#5da04a', x, y, 10, 10);
  fill('#e8dcc8', 640, 300, 320, 300);
  for (let y = 300; y < 600; y += 20) fill('#c9b99c', 640, y, 320, 2);
  fill('#7a2f22', 740, 380, 100, 220);
  fill('#ffd75e', 820, 490, 10, 10);
  fill('#1c1c1c', 1100, 420, 30, 120);
  fill('#e0b090', 1100, 390, 30, 30);
  Object.assign(c.style, { position: 'absolute', inset: '0', width: '100%', height: '100%' });
  c.id = 'still';
  document.querySelector('.mask-live').after(c);
  return true;
})()";

/// The mask must not hide the picture: what lies under each kind of cell, also on a phone.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn what_lies_under_the_areas_is_seen_in_ten_baselines() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        f.world().change_mask("cam-a", a_garden).unwrap();
        open(f, PAGE).await;
        picture(f, "shown").await;
        eval(f, STILL).await;
        let baselines = f.baselines().unwrap();
        f.matrix("filter-mask-still", &baselines, async |f, width, _theme| {
            f.wait_for(&format!("{PICTURE} === 'shown'")).await?;
            f.page().evaluate("(() => { document.getElementById('filter-mask-box').scrollIntoView({ block: 'center' }); return true; })()").await?;
            let is_between = f
                .page()
                .evaluate("(() => { const of = (id) => document.getElementById(id); const [s, b] = [of('still').getBoundingClientRect(), of('filter-mask-box').getBoundingClientRect()]; return s.width === b.width && s.height === b.height && of('still').nextElementSibling === of('filter-mask-grid'); })()")
                .await?;
            assert_eq!(is_between, true, "the picture is under the areas at {width} px");
            Ok(())
        })
        .await
        .unwrap();
    })
    .await;
}

fn set_visibility(state: &str) -> String {
    format!(
        "(() => {{ Object.defineProperty(document, 'visibilityState', {{ configurable: true, get: () => '{state}' }}); document.dispatchEvent(new Event('visibilitychange')); return true; }})()"
    )
}

/// Runs `source` in every document before the page.
async fn before_the_page(f: &Fixture, source: &str) {
    f.page()
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
        )
        .await
        .unwrap();
}

/// How often the server was asked for the mask.
fn mask_reads(f: &Fixture) -> usize {
    let requests = f.world().requests();
    requests
        .iter()
        .filter(|r| r.contains("motion-mask"))
        .count()
}

/// Dusk falls while the page is open: the areas and the sentence follow the picture. Not in a hidden page.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_areas_follow_the_live_picture_and_a_page_that_is_seen_again() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        // The page looks each 50 ms; its clock stands until the test moves it.
        before_the_page(f, "(() => { const wait = window.setTimeout; const now = Date.now; window.__later = 0; window.__looks = 0; window.setTimeout = (run, ms, ...rest) => wait.call(window, (...a) => { if (ms === 30000) window.__looks += 1; run(...a); }, ms === 30000 ? 50 : ms, ...rest); Date.now = () => now() + window.__later; })();").await;
        let turn = |mode: Mode| f.world().change_mask("cam-a", |m| m.mode = Some(mode)).unwrap();
        let films = |how: &str| format!("{TEXT}.includes('the camera filmed {how}')");
        open(f, PAGE).await;
        picture(f, "shown").await;
        wait(f, &films("by day")).await;
        turn(Mode::Infrared);
        let before = mask_reads(f);
        wait(f, "window.__looks >= 3").await;
        assert_eq!(mask_reads(f), before, "what it shows is new enough");
        eval(f, "(() => { window.__later = 180000; return true; })()").await;
        wait(f, &films("in infrared")).await;
        wait(f, "document.querySelector('#filter-mask-grid path[data-kind=\"learned\"]').getBoundingClientRect().width > 20").await;
        assert_eq!(eval(f, PICTURE).await, "shown", "the stream goes on");
        assert_eq!(hub.snapshot().asked("cam-a", Stream::Sub), 1);

        eval(f, &set_visibility("hidden")).await;
        turn(Mode::Day);
        let before = mask_reads(f);
        eval(f, "(() => { window.__later = 720000; window.__looks = 0; return true; })()").await;
        wait(f, "window.__looks >= 3").await;
        assert_eq!(mask_reads(f), before, "a hidden page asks for nothing");
        // At once, not at the next look.
        eval(f, "(() => { window.__later = 180000; return true; })()").await;
        eval(f, &set_visibility("visible")).await;
        wait(f, &films("by day")).await;
        assert_eq!(mask_reads(f), before + 1);

        // One of these reads fails, and a later one takes the retry button away again: the keyboard goes on at the heading.
        eval(f, "(() => { const real = window.fetch; window.__broken = true; window.fetch = (...a) => { const url = typeof a[0] === 'string' ? a[0] : a[0].url; return window.__broken && url.endsWith('/motion-mask') ? Promise.reject(new TypeError('gone')) : real(...a); }; window.__later = 720000; return true; })()").await;
        wait(f, "document.getElementById('filter-retry') !== null").await;
        assert_eq!(eval(f, "document.getElementById('filter-mask-grid') !== null").await, true, "the last ones stay");
        focus(f, "#filter-retry").await;
        eval(f, "(() => { window.__broken = false; return true; })()").await;
        wait(f, "document.getElementById('filter-retry') === null && document.activeElement?.tagName === 'H1'").await;
    })
    .await;
}

/// Which stream the camera has is not known: a failed or a hanging read is told, no other picture is shown, and the page asks
/// again.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_camera_that_cannot_be_read_gets_no_picture_until_it_can() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        before_the_page(f, "(() => { const wait = window.setTimeout; window.__pauses = 0; window.setTimeout = (run, ms, ...rest) => wait.call(window, (...a) => { if (ms === 10000) window.__pauses += 1; run(...a); }, ms === 10000 || ms === 15000 ? 200 : ms, ...rest); const real = window.fetch; window.__asked = 0; window.__mode = sessionStorage.getItem('mode'); window.fetch = (...a) => { const url = typeof a[0] === 'string' ? a[0] : a[0].url; if (!/[/]cameras[/]cam-[ax]$/.test(url) || window.__mode === 'real') return real(...a); window.__asked += 1; return window.__mode === 'hangs' ? new Promise(() => {}) : Promise.resolve(new Response('', { status: 503 })); }; })();").await;
        for (round, mode) in ["fails", "hangs"].into_iter().enumerate() {
            eval(f, &format!("(() => {{ sessionStorage.setItem('mode', '{mode}'); return true; }})()")).await;
            open(f, PAGE).await;
            picture(f, "not-known").await;
            wait(f, "window.__asked >= 3").await;
            let text = eval(f, TEXT).await;
            assert!(text.as_str().unwrap().contains("so none is shown. This page keeps asking."), "{mode}: {text}");
            assert_eq!(eval(f, "document.querySelector('#filter-mask-grid path[data-kind=\"locked\"]').getBoundingClientRect().width > 1").await, true, "{mode}");
            assert_eq!([Stream::Main, Stream::Sub].map(|s| hub.snapshot().asked("cam-a", s)), [0, round], "{mode}: no guess");
            // Nobody sees it, so it asks for nothing.
            eval(f, &set_visibility("hidden")).await;
            eval(f, "(() => { window.__still = [-1, 0]; return true; })()").await;
            wait(f, "(() => { const [n, since] = window.__still; if (n !== window.__asked) { window.__still = [window.__asked, performance.now()]; return false; } return performance.now() - since > 1000; })()").await;
            eval(f, "(() => { window.__mode = 'real'; return true; })()").await;
            eval(f, &set_visibility("visible")).await;
            picture(f, "shown").await;
            assert_eq!(eval(f, "document.querySelector('#filter-page h1').textContent").await, "False-alarm filter: Garden path");
            assert_eq!([Stream::Main, Stream::Sub].map(|s| hub.snapshot().asked("cam-a", s)), [0, round + 1], "{mode}");
        }
        // There is no such camera, so there is nothing to show a picture for.
        open(f, "/cameras/cam-x/filter").await;
        wait(f, "window.__pauses >= 3").await;
        assert_eq!(eval(f, "window.__asked").await, 1, "it is asked for once");
    })
    .await;
}

/// The sign-in ends while the page waits for its live picture, and nothing else asks the server for something.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_expired_login_that_the_live_picture_finds_leads_to_the_login_page() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        // The first request for live video is what the server offers; it waits for the test.
        before_the_page(f, "(() => { const real = window.fetch; window.fetch = async (...a) => { const url = typeof a[0] === 'string' ? a[0] : a[0].url; if (url.includes('capabilities')) await new Promise((go) => { window.__go = () => { go(); return true; }; }); return real(...a); }; })();").await;
        open(f, PAGE).await;
        wait(f, &format!("window.__go !== undefined && {PICTURE} === 'waiting' && document.getElementById('filter-mask-grid') !== null")).await;
        let before = f.world().requests().len();
        f.world().end_sessions();
        eval(f, "window.__go()").await;
        wait(f, &format!("{READY} === 'login'")).await;
        assert_eq!(
            eval(f, "[document.getElementById('login-ended')?.textContent, location.pathname + location.search]").await,
            json!([
                "Your sign-in has ended. Sign in again to go on where you were.",
                "/login?next=%2Fcameras%2Fcam-a%2Ffilter"
            ])
        );
        let first = f.world().requests().into_iter().nth(before);
        assert!(first.is_some_and(|r| r.contains("capabilities")), "the live picture found it");
    })
    .await;
}
