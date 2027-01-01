//! The Settings page (task #781), through the real Leptos bundle in a real Chrome and the real `wardenlens-api` routes over the
//! fake world. Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a bounded condition on the page, and the
//! page's clock is frozen at the world's start (2026-01-15T12:00:00Z), so every time on it is exact.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::remote::RemoteState;
use wardenlens_core::storage::{
    ArchiveCondition, ArchiveUnavailableCause, MinFreePercent, StorageSnapshot, TierStatus,
    VolumeSpace, VolumeStatus,
};
use wardenlens_core::time::Timestamp;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, START_UNIX_MS, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PREFERENCES: &str = "/api/v1/me/preferences";
const STORAGE: &str = "/api/v1/storage";
const HEALTH: &str = "/api/v1/health";
const MIN: i64 = 60_000;
/// The hang guard of a test that takes ten or twenty shots: thirty took 40 s on the shared host (TEST-5).
const MATRIX_GUARD: Duration = Duration::from_secs(600);
/// The sections that this file is about, in the page's order. Above them is [`OWN`] (#881).
const PARTS: [&str; 5] = [
    "settings-live-view",
    "settings-storage",
    "settings-system",
    "settings-cameras",
    "settings-accounts",
];

const OWN: &str = "settings-own-account";

fn ago(minutes: i64) -> Timestamp {
    Timestamp::from_unix_millis(START_UNIX_MS.saturating_sub(minutes.saturating_mul(MIN)))
}

/// The main storage measured, the archive away with its rows still listed.
fn storage() -> StorageSnapshot {
    let floor = MinFreePercent::new(10).unwrap();
    let space = VolumeSpace {
        capacity_bytes: 4_000_000_000_000,
        free_bytes: 1_979_120_929_996,
    };
    let mut s = StorageSnapshot::initial();
    s.hot = TierStatus::new(
        floor,
        Some(VolumeStatus::new(space, floor)),
        12_345,
        Some(ago(3_000)),
        Some(ago(1)),
    );
    s.archive = TierStatus::new(floor, None, 7, Some(ago(90_000)), Some(ago(3_001)));
    s.archive_condition = ArchiveCondition::Unavailable(ArchiveUnavailableCause::Missing);
    s.quarantined_total = 2;
    s.last_tick = Some(ago(0));
    s
}

/// A viewer: every section of the page is for every role.
fn bare_world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-a", "Front door")
        .unwrap()
        .with_camera("cam-b", "Garage")
        .unwrap()
        .with_camera("cam-c", "Attic")
        .unwrap()
}

fn world() -> World {
    bare_world()
        .with_storage(storage())
        .with_remote(RemoteState::LoginRequired)
}

async fn start(world: World) -> Fixture {
    Fixture::start(world, dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn ready(f: &Fixture, route: &str) {
    f.wait_for(&format!("{READY} === '{route}'")).await.unwrap();
}

/// Signs in through the real login route (the browser keeps the cookie).
async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    ready(f, "login").await;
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

async fn open_settings(f: &Fixture) {
    sign_in(f).await;
    f.open("/settings").await.unwrap();
    ready(f, "settings").await;
}

/// The label and value of every line of the section `id`.
async fn facts(f: &Fixture, id: &str) -> Value {
    eval(f, &format!("[...document.querySelectorAll('#{id} dt')].map((t) => [t.textContent, t.nextElementSibling.textContent])")).await
}

/// The `data-state` of every section, in the page's order.
async fn states(f: &Fixture) -> Value {
    eval(
        f,
        "[...document.querySelectorAll('.settings-part')].map((s) => [s.id, s.dataset.state])",
    )
    .await
}

fn states_with(live_view: &str, storage: &str, system: &str) -> Value {
    json!([
        [OWN, "ready"],
        [PARTS[0], live_view],
        [PARTS[1], storage],
        [PARTS[2], system],
        [PARTS[3], "unavailable"],
        [PARTS[4], "unavailable"],
    ])
}

/// The texts of the five inputs, in the form's order.
async fn typed(f: &Fixture) -> Value {
    eval(
        f,
        "[...document.querySelectorAll('#settings-form input')].map((i) => i.value)",
    )
    .await
}

async fn type_in(f: &Fixture, name: &str, text: &str) {
    eval(f, &format!("(() => {{ const i = document.getElementById('settings-{name}'); i.value = '{text}'; i.dispatchEvent(new Event('input', {{ bubbles: true }})); return true; }})()")).await;
}

/// Clicks Save (brought into the window first) and waits until the form says `outcome`; gives back what it says.
async fn save(f: &Fixture, outcome: &str) -> Value {
    eval(f, "(() => { document.getElementById('settings-save').scrollIntoView({ block: 'center' }); return true; })()").await;
    click(&f.page(), f.browser().layers(), "#settings-save").await;
    f.wait_for(&format!(
        "document.getElementById('settings-save-status').dataset.save === '{outcome}'"
    ))
    .await
    .unwrap();
    eval(
        f,
        "document.getElementById('settings-save-status').textContent",
    )
    .await
}

/// Follows the link of the navigation to the section `name`.
async fn go(f: &Fixture, name: &str) {
    eval(f, "(() => { scrollTo(0, 0); return true; })()").await;
    click(
        &f.page(),
        f.browser().layers(),
        &format!("nav.nav a[href='/{name}']"),
    )
    .await;
    ready(f, name).await;
}

/// The bundle id changes with every build of the UI, so a fixed text stands in for it in a shot.
async fn fix_bundle_id(f: &Fixture) {
    eval(f, "(() => { const id = document.querySelector('#settings-system dl:last-child dd'); id.textContent = '0123456789abcdef'; return true; })()").await;
}

fn asked(f: &Fixture, path: &str) -> usize {
    f.world().requests().iter().filter(|r| *r == path).count()
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn every_section_shows_what_the_api_answers() {
    tokio::time::timeout(GUARD, async {
        let bundle = dist::load_default().unwrap().bundle_id().to_owned();
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            assert_eq!(states(f).await, states_with("ready", "ready", "ready"));
            assert_eq!(
                eval(f, "[...document.querySelectorAll('#settings-index a')].map((a) => [a.getAttribute('href').slice(1), a.textContent])").await,
                eval(f, "[...document.querySelectorAll('.settings-part')].map((s) => [s.id, s.querySelector('h2').textContent])").await,
                "the index names every section in order"
            );
            // The server's defaults: this user never saved any.
            assert_eq!(typed(f).await, json!(["8", "320", "180", "10", "2"]));
            assert_eq!(
                facts(f, PARTS[1]).await,
                json!([
                    ["Capacity", "3.6 TiB (4,000,000,000,000 bytes)"],
                    ["Used", "1.8 TiB (2,020,879,070,004 bytes)"],
                    ["Free", "1.7 TiB (1,979,120,929,996 bytes)"],
                    ["Free, percent", "49%"],
                    ["Must stay free", "10%"],
                    ["Free space check", "Enough"],
                    ["Recorded segments", "12,345"],
                    ["Oldest recording", "2026-01-13 10:00:00 UTC (2 d ago)"],
                    ["Newest recording", "2026-01-15 11:59:00 UTC (1 min ago)"],
                    ["State", "Unavailable: its folder is missing or cannot be opened"],
                    ["Capacity", "Not known"],
                    ["Used", "Not known"],
                    ["Free", "Not known"],
                    ["Free, percent", "Not known"],
                    ["Must stay free", "10%"],
                    ["Free space check", "Not known"],
                    ["Recorded segments", "7"],
                    ["Oldest recording", "2025-11-14 00:00:00 UTC (62 d ago)"],
                    ["Newest recording", "2026-01-13 09:59:00 UTC (2 d ago)"],
                    ["Shown as of", "2026-01-15 12:00:00 UTC. Reload the page to update."],
                    ["Last check", "2026-01-15 12:00:00 UTC (under a minute ago)"],
                    ["Result", "Succeeded"],
                    ["Found too little free space", "0 since the service started"],
                    ["Files put in quarantine", "2 since the service started"],
                    ["Segments left alone, state unclear", "0 since the service started"],
                ])
            );
            assert_eq!(
                facts(f, PARTS[2]).await,
                json!([
                    ["Service", "Running"],
                    ["Remote access", "Waiting: Tailscale on the server needs a sign-in or an approval"],
                    ["Web interface bundle", bundle],
                ])
            );
            for id in [PARTS[3], PARTS[4]] {
                let text = eval(f, &format!("document.querySelector('#{id} p').textContent")).await;
                assert!(text.as_str().unwrap().starts_with("Not available yet."), "{id}: {text}");
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A server that has not checked its storage yet counts 0 of everything: the page does not repeat that as a fact.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn what_the_server_does_not_know_is_said_to_be_not_known() {
    tokio::time::timeout(GUARD, async {
        let f = start(bare_world()).await;
        f.run(async |f| {
            open_settings(f).await;
            let shown = facts(f, PARTS[1]).await;
            let tiers = shown.as_array().unwrap().split_at(19).0;
            assert!(tiers.iter().all(|line| line[1] == "Not known"), "{tiers:?}");
            assert_eq!(shown[20], json!(["Last check", "Not checked yet"]));
            assert_eq!(
                facts(f, PARTS[2]).await[1],
                json!(["Remote access", "Not known"])
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_section_that_fails_says_so_alone_and_its_retry_reads_it_again() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            for (at, path, text) in [
                (0, PREFERENCES, "Could not read your preferences."),
                (1, STORAGE, "Could not read the storage status."),
                (2, HEALTH, "Could not read the service status."),
            ] {
                f.world().answer_503_on(path);
                f.open("/settings").await.unwrap();
                ready(f, "settings").await;
                let mut want = ["ready"; 3];
                want[at] = "error";
                assert_eq!(states(f).await, states_with(want[0], want[1], want[2]), "{path}");
                let id = PARTS[at];
                assert_eq!(
                    eval(f, &format!("(() => {{ const n = document.querySelector('#{id} .settings-notice'); return [n.hidden, n.textContent]; }})()")).await,
                    json!([false, text])
                );
                if path == HEALTH {
                    // The bundle does not come from the service's answer.
                    assert_eq!(facts(f, id).await[0][0], "Web interface bundle");
                }
                f.world().stop_answering_503_on(path);
                let retry = format!("#{id} [data-hook=\"settings-retry\"]");
                eval(f, &format!("(() => {{ document.querySelector('{retry}').scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
                click(&f.page(), f.browser().layers(), &retry).await;
                f.wait_for(&format!("document.getElementById('{id}').dataset.state === 'ready'"))
                    .await
                    .unwrap();
                assert_eq!(states(f).await, states_with("ready", "ready", "ready"), "{path}");
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_401_on_any_section_ends_the_session_and_keeps_the_way_back() {
    tokio::time::timeout(GUARD * 3, async {
        for path in [PREFERENCES, STORAGE, HEALTH] {
            let f = start(world()).await;
            f.run(async |f| {
                sign_in(f).await;
                f.world().answer_401_on(path);
                f.open("/settings").await.unwrap();
                ready(f, "login").await;
                assert_eq!(
                    eval(f, "location.pathname + location.search").await,
                    "/login?next=%2Fsettings",
                    "{path}"
                );
            })
            .await
            .unwrap();
        }
    })
    .await
    .unwrap();
}

/// Saved values survive a reload, and the Live page has them without one: it is opened by the navigation while its own read of
/// the preferences fails, so the only source left is the copy the two pages share.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_saved_change_survives_a_reload_and_shows_on_live_without_one() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            f.set_view(1280, Theme::Light).await.unwrap();
            for (name, text) in [
                ("grid_max", "2"),
                ("tile_min_width", "200"),
                ("tile_min_height", "120"),
                ("recent_motion_minutes", "30"),
                ("recap_speed", "4"),
            ] {
                type_in(f, name, text).await;
            }
            assert_eq!(save(f, "saved").await, "Saved.");
            f.open("/settings").await.unwrap();
            ready(f, "settings").await;
            assert_eq!(typed(f).await, json!(["2", "200", "120", "30", "4"]));

            type_in(f, "grid_max", "1").await;
            assert_eq!(save(f, "saved").await, "Saved.");
            f.world().answer_503_on(PREFERENCES);
            eval(f, "(() => { scrollTo(0, 0); return true; })()").await;
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/live']").await;
            ready(f, "live").await;
            assert_eq!(
                eval(f, "(() => { const g = document.getElementById('live-grid'); return [g.dataset.visible, g.dataset.total]; })()").await,
                json!(["1", "3"])
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_invalid_value_is_named_at_its_field_and_cannot_be_saved() {
    let field = "(() => { const i = document.getElementById('settings-grid_max'); return [i.getAttribute('aria-invalid'), document.getElementById('settings-grid_max-error').textContent, document.getElementById('settings-save').disabled]; })()";
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            let before = asked(f, PREFERENCES);
            for bad in ["17", "0", "", "two"] {
                type_in(f, "grid_max", bad).await;
                assert_eq!(
                    eval(f, field).await,
                    json!(["true", "Enter a whole number from 1 to 16.", true]),
                    "{bad:?}"
                );
                // The form refuses it by itself too, whatever submits it.
                eval(f, "(() => { document.getElementById('settings-form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); return true; })()").await;
            }
            assert_eq!(
                eval(f, "document.querySelectorAll('#settings-form [aria-invalid=\"true\"]').length").await,
                1
            );
            type_in(f, "grid_max", "16").await;
            assert_eq!(eval(f, field).await, json!(["false", "", false]));
            save(f, "saved").await;
            assert_eq!(asked(f, PREFERENCES), before + 1, "only the valid value was sent");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A failed save keeps what was typed; the next save works. The second failure is a CSRF key rotated for real: the save is not
/// repeated behind the user's back, and the next one carries the new token.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_failed_save_keeps_what_was_typed_and_can_be_saved_again() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            type_in(f, "grid_max", "5").await;
            f.world().answer_503_on(PREFERENCES);
            assert_eq!(
                save(f, "failed").await,
                "Not saved: the server cannot save now. Try again later."
            );
            assert_eq!(typed(f).await, json!(["5", "320", "180", "10", "2"]));
            f.world().stop_answering_503_on(PREFERENCES);
            assert_eq!(save(f, "saved").await, "Saved.");

            type_in(f, "recap_speed", "8").await;
            f.world().rotate_csrf_key();
            assert_eq!(
                save(f, "failed").await,
                "Not saved: the server refused the request. Save again."
            );
            assert_eq!(typed(f).await, json!(["5", "320", "180", "10", "8"]));
            assert_eq!(save(f, "saved").await, "Saved.");
            f.open("/settings").await.unwrap();
            ready(f, "settings").await;
            assert_eq!(typed(f).await, json!(["5", "320", "180", "10", "8"]));
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A failed save is still told, with the values it did not save, to a user who left the page and came back; the next save clears
/// it.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_failed_save_is_told_again_on_the_way_back_until_the_next_save() {
    let status = "(() => { const s = document.getElementById('settings-save-status'); return [s.dataset.save, s.textContent]; })()";
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            f.set_view(1280, Theme::Light).await.unwrap();
            type_in(f, "grid_max", "5").await;
            f.world().answer_503_on(PREFERENCES);
            save(f, "failed").await;
            f.world().stop_answering_503_on(PREFERENCES);
            for (shown, grid_max) in [
                (
                    json!([
                        "failed",
                        "Not saved: the server cannot save now. Try again later."
                    ]),
                    "5",
                ),
                (json!(["none", ""]), "5"),
            ] {
                go(f, "live").await;
                go(f, "settings").await;
                assert_eq!(eval(f, status).await, shown);
                assert_eq!(typed(f).await[0], grid_max);
                assert_eq!(save(f, "saved").await, "Saved.");
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A save whose answer never comes is given up after the page's own deadline, and the page then reads what the server has. The
/// test holds the page's timer of that length and lets it run out itself, so nothing waits for a clock.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_save_without_an_answer_is_given_up_and_the_page_says_what_is_stored() {
    let button = "(() => { const b = document.getElementById('settings-save'); return [b.getAttribute('aria-disabled'), b.disabled, document.getElementById('settings-save-status').textContent]; })()";
    tokio::time::timeout(GUARD, async {
        for (reaches_the_server, read_works, text) in [
            (true, true, "Saved."),
            (
                false,
                true,
                "The server's answer did not arrive, and it has other values stored. Save again. Stored now: Most cameras in the \
                 grid 8.",
            ),
            (
                false,
                false,
                "The server's answer did not arrive, so this may not be saved. Save again.",
            ),
        ] {
            let f = start(world()).await;
            f.run(async |f| {
                open_settings(f).await;
                eval(f, &format!("(() => {{ const w = window; const fetch = w.fetch; const timer = w.setTimeout; w.__puts = 0; w.__aborted = 0; w.fetch = async (url, init) => {{ if (init?.method !== 'PUT') {{ return fetch.call(w, url, init); }} if ({reaches_the_server}) {{ await fetch.call(w, url, init); }} w.__puts += 1; return new Promise((_, reject) => init.signal.addEventListener('abort', () => {{ w.__aborted += 1; reject(new DOMException('aborted', 'AbortError')); }})); }}; w.setTimeout = (run, ms, ...rest) => {{ if (ms === 15000) {{ w.__expire = run; return 0; }} return timer.call(w, run, ms, ...rest); }}; w.__restore = () => {{ w.fetch = fetch; w.setTimeout = timer; }}; return true; }})()")).await;
                type_in(f, "grid_max", "6").await;
                save(f, "saving").await;
                f.wait_for("window.__puts === 1 && !!window.__expire").await.unwrap();
                assert_eq!(eval(f, button).await, json!(["true", false, "Saving\u{2026}"]));
                click(&f.page(), f.browser().layers(), "#settings-save").await;
                if !read_works {
                    f.world().answer_503_on(PREFERENCES);
                }
                let before = asked(f, PREFERENCES);
                eval(f, "(() => { window.__expire(); return true; })()").await;
                f.wait_for(&format!("document.getElementById('settings-save-status').textContent === {text:?}"))
                    .await
                    .unwrap();
                // A read that fails changes nothing on the page, so its arrival is what there is to wait for.
                f.world().wait_for_requests(PREFERENCES, before + 1).await;
                assert_eq!(asked(f, PREFERENCES), before + 1, "read again, once");
                assert_eq!(eval(f, "[window.__puts, window.__aborted]").await, json!([1, 1]), "one save, ended");
                assert_eq!(typed(f).await[0], "6");
                f.world().stop_answering_503_on(PREFERENCES);
                eval(f, "(() => { window.__restore(); return true; })()").await;
                type_in(f, "grid_max", "7").await;
                assert_eq!(save(f, "saved").await, "Saved.", "a later save works");
                f.open("/settings").await.unwrap();
                ready(f, "settings").await;
                assert_eq!(typed(f).await[0], "7");
            })
            .await
            .unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_link_of_the_index_brings_its_section_into_the_window() {
    let top = "document.getElementById('settings-system').getBoundingClientRect().top";
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            f.set_view(360, Theme::Light).await.unwrap();
            assert_eq!(
                eval(f, &format!("{top} > innerHeight")).await,
                true,
                "it starts below"
            );
            click(
                &f.page(),
                f.browser().layers(),
                "#settings-index a[href='#settings-system']",
            )
            .await;
            f.wait_for(&format!(
                "location.hash === '#settings-system' && {top} >= 0 && {top} < innerHeight"
            ))
            .await
            .unwrap();
            // Still the same page, with what it had read.
            assert_eq!(states(f).await, states_with("ready", "ready", "ready"));
            assert_eq!(eval(f, "location.pathname").await, "/settings");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_settings_page_matches_its_baselines_at_its_start_and_its_end() {
    tokio::time::timeout(MATRIX_GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            let baselines = f.baselines().unwrap();
            f.matrix("settings", &baselines, async |f, width, _theme| {
                // Read from the DOM so a baseline blessed with the wrong layout cannot pass quietly: no sideways overflow, every
                // section inside the window, every control tall enough to touch, and the index beside the sections from 768 px.
                let layout = f
                    .page()
                    .evaluate("(() => { const w = innerWidth; const all = (s) => [...document.querySelectorAll(s)]; const box = (e) => e.getBoundingClientRect(); const inside = (e) => box(e).left >= -0.5 && box(e).right <= w + 0.5; const tall = (e) => inside(e) && box(e).height >= 44; const index = box(document.getElementById('settings-index')); const first = box(document.querySelector('.settings-part')); return { width: w, overflow: document.documentElement.scrollWidth > w, parts: all('.settings-part').filter(inside).length, controls: all('#settings-page a, #settings-page input, #settings-page button').filter(tall).length, beside: index.right <= first.left }; })()")
                    .await?;
                assert_eq!(
                    layout,
                    json!({ "width": width, "overflow": false, "parts": 6, "controls": 13, "beside": width >= 768 }),
                    "the Settings page at {width} px"
                );
                Ok(())
            })
            .await
            .unwrap();
            // A shot is one window high, so the read-only sections need their own: here the end of the page, below the storage.
            fix_bundle_id(f).await;
            f.matrix("settings-end", &baselines, async |f, width, _theme| {
                let at_end = f
                    .page()
                    .evaluate("(() => { const root = document.scrollingElement; scrollTo(0, root.scrollHeight); return document.getElementById('settings-accounts').getBoundingClientRect().bottom <= innerHeight; })()")
                    .await?;
                assert_eq!(at_end, true, "the end of the page at {width} px");
                Ok(())
            })
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The storage groups, which on a phone are in neither the start nor the end of the page.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_storage_groups_match_their_baselines() {
    tokio::time::timeout(MATRIX_GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            let baselines = f.baselines().unwrap();
            fix_bundle_id(f).await;
            f.matrix("settings-storage", &baselines, async |f, width, _theme| {
                let shown = f
                    .page()
                    .evaluate("(() => { const storage = document.getElementById('settings-storage'); storage.scrollIntoView({ block: 'start' }); return [...storage.querySelectorAll('h3')].slice(0, 2).map((h) => { const b = h.getBoundingClientRect(); return b.top >= 0 && b.bottom <= innerHeight; }); })()")
                    .await?;
                assert_eq!(shown, json!([true, true]), "main and archive storage at {width} px");
                Ok(())
            })
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
