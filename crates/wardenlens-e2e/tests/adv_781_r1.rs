//! Adversarial browser tests for task #781 (the Settings page), round 1: a save whose answer is held back while the user goes
//! on, sessions that end, another user on the same page, and extreme figures. Loopback only, no sleeps. The answer of a save is
//! held by the page's own `fetch`, released by the test, so no test depends on timing.
//!
//! Needs Chrome and the UI bundle, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::storage::{
    ArchiveCondition, MinFreePercent, StorageSnapshot, TierStatus, VolumeSpace, VolumeStatus,
};
use wardenlens_core::time::Timestamp;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, START_UNIX_MS, World, dist, password};

const PREFERENCES: &str = "/api/v1/me/preferences";
const STORAGE: &str = "/api/v1/storage";
const HEALTH: &str = "/api/v1/health";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_user("viewer-2", Role::Viewer)
        .unwrap()
        .with_camera("cam-a", "Front door")
        .unwrap()
        .with_camera("cam-b", "Garage")
        .unwrap()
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
    f.wait_for(&format!(
        "document.documentElement.getAttribute('data-wl-ready') === '{route}'"
    ))
    .await
    .unwrap();
}

/// Signs in with the page's own form.
async fn sign_in(f: &Fixture, user: &str) {
    let password = password();
    eval(f, &format!("(() => {{ const set = (id, v) => {{ const i = document.getElementById(id); i.value = v; i.dispatchEvent(new Event('input', {{ bubbles: true }})); }}; set('login-username', {user:?}); set('login-password', {password:?}); document.getElementById('login-form').requestSubmit(); return true; }})()")).await;
}

async fn open_settings(f: &Fixture) {
    f.open("/settings").await.unwrap();
    ready(f, "login").await;
    sign_in(f, "viewer-1").await;
    ready(f, "settings").await;
}

async fn press(f: &Fixture, selector: &str) {
    eval(f, &format!("(() => {{ document.querySelector({selector:?}).scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
    click(&f.page(), f.browser().layers(), selector).await;
}

async fn type_in(f: &Fixture, name: &str, text: &str) {
    eval(f, &format!("(() => {{ const i = document.getElementById('settings-{name}'); i.value = '{text}'; i.dispatchEvent(new Event('input', {{ bubbles: true }})); return true; }})()")).await;
}

async fn typed(f: &Fixture) -> Value {
    eval(
        f,
        "[...document.querySelectorAll('#settings-form input')].map((i) => i.value)",
    )
    .await
}

async fn save_status(f: &Fixture) -> Value {
    eval(f, "(() => { const s = document.getElementById('settings-save-status'); return [s.dataset.save, s.textContent]; })()").await
}

async fn wait_save(f: &Fixture, outcome: &str) {
    f.wait_for(&format!(
        "document.getElementById('settings-save-status')?.dataset.save === '{outcome}'"
    ))
    .await
    .unwrap();
}

/// From now on the answer of a PUT reaches the page only after [`release`]; the server has it at once.
async fn hold_saves(f: &Fixture) {
    eval(f, "(() => { const real = window.fetch; const gate = new Promise((r) => { window.__release = r; }); window.fetch = async (...a) => { const put = (a[0]?.method ?? a[1]?.method) === 'PUT'; const answer = await real.apply(window, a); if (put) { window.__held = true; await gate; } return answer; }; return true; })()").await;
}

async fn held(f: &Fixture) {
    f.wait_for("window.__held === true").await.unwrap();
}

async fn release(f: &Fixture) {
    eval(f, "(() => { window.__release(); return true; })()").await;
}

/// The page tells the user to save again to keep the changes made since: they must still be in the form.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_value_typed_back_during_a_save_is_still_in_the_form_after_it() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            hold_saves(f).await;
            type_in(f, "grid_max", "6").await;
            press(f, "#settings-save").await;
            held(f).await;
            type_in(f, "grid_max", "8").await;
            release(f).await;
            wait_save(f, "saved").await;
            assert_eq!(
                (save_status(f).await, typed(f).await),
                (
                    json!([
                        "saved",
                        "Saved, without the changes you made since. Save again to keep them."
                    ]),
                    json!(["8", "320", "180", "10", "2"])
                )
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The user saves, looks at another page and comes back while the save still runs ("Saving"): when it fails, the page says so.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_save_that_fails_after_the_user_came_back_is_reported() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            hold_saves(f).await;
            type_in(f, "grid_max", "6").await;
            f.world().answer_503_on(PREFERENCES);
            press(f, "#settings-save").await;
            held(f).await;
            f.world().stop_answering_503_on(PREFERENCES);
            press(f, "nav.nav a[href='/live']").await;
            ready(f, "live").await;
            press(f, "nav.nav a[href='/settings']").await;
            ready(f, "settings").await;
            assert_eq!(save_status(f).await[0], "saving");
            release(f).await;
            f.wait_for("document.getElementById('settings-save-status').dataset.save !== 'saving'")
                .await
                .unwrap();
            assert_eq!(
                save_status(f).await[0],
                "failed",
                "the form shows {}",
                typed(f).await
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The same with a save that succeeds: the form of the page the user came back to shows the saved value, and so does Live.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_save_that_ends_after_the_user_came_back_reaches_the_new_form() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            hold_saves(f).await;
            type_in(f, "grid_max", "1").await;
            press(f, "#settings-save").await;
            held(f).await;
            press(f, "nav.nav a[href='/live']").await;
            ready(f, "live").await;
            press(f, "nav.nav a[href='/settings']").await;
            ready(f, "settings").await;
            // Typed in the new form meanwhile: not the save's to replace.
            type_in(f, "recap_speed", "7").await;
            release(f).await;
            f.wait_for("document.getElementById('settings-grid_max').value === '1'")
                .await
                .unwrap();
            assert_eq!(typed(f).await, json!(["1", "320", "180", "10", "7"]));
            press(f, "nav.nav a[href='/live']").await;
            ready(f, "live").await;
            assert_eq!(
                eval(f, "document.getElementById('live-grid').dataset.visible").await,
                "1"
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The index links and the Back button move within the page: what was typed stays.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_index_and_the_back_button_keep_what_was_typed() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            type_in(f, "grid_max", "5").await;
            let reads = f.world().requests().len();
            press(f, "#settings-index a[href='#settings-system']").await;
            f.wait_for("location.hash === '#settings-system'")
                .await
                .unwrap();
            press(f, "#settings-index a[href='#settings-storage']").await;
            f.wait_for("location.hash === '#settings-storage'")
                .await
                .unwrap();
            eval(f, "(() => { history.back(); return true; })()").await;
            f.wait_for("location.hash === '#settings-system'")
                .await
                .unwrap();
            assert_eq!(typed(f).await[0], "5");
            assert_eq!(f.world().requests().len(), reads, "nothing was read again");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// All three routes answer 401 at once, and a 401 on the save: the login page once, with the way back.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_401_on_every_route_or_on_the_save_ends_the_session_once() {
    tokio::time::timeout(GUARD, async {
        for on_save in [false, true] {
            let f = start(world()).await;
            f.run(async |f| {
                open_settings(f).await;
                let history = eval(f, "history.length").await;
                if on_save {
                    f.world().answer_401_on(PREFERENCES);
                    type_in(f, "grid_max", "5").await;
                    press(f, "#settings-save").await;
                } else {
                    press(f, "nav.nav a[href='/cameras']").await;
                    ready(f, "cameras").await;
                    for path in [PREFERENCES, STORAGE, HEALTH] {
                        f.world().answer_401_on(path);
                    }
                    press(f, "nav.nav a[href='/settings']").await;
                }
                ready(f, "login").await;
                assert_eq!(
                    eval(f, "location.pathname + location.search").await,
                    "/login?next=%2Fsettings"
                );
                let added =
                    eval(f, "history.length").await.as_i64().unwrap() - history.as_i64().unwrap();
                assert!(added <= if on_save { 1 } else { 3 }, "{added} entries");
            })
            .await
            .unwrap();
        }
    })
    .await
    .unwrap();
}

/// Another user signs in on the page the first one left, without a reload, while the preferences cannot be read: nothing of
/// the first user's shows.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_next_user_never_gets_the_first_users_preferences() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_settings(f).await;
            type_in(f, "grid_max", "1").await;
            press(f, "#settings-save").await;
            wait_save(f, "saved").await;
            f.world().end_sessions();
            press(f, "nav.nav a[href='/live']").await;
            ready(f, "login").await;
            f.world().answer_503_on(PREFERENCES);
            sign_in(f, "viewer-2").await;
            ready(f, "live").await;
            // Just after the sign-in the grid can still be measured too low for one tile of the minimum size, and then one tile
            // is shown whatever the preferences say. The first user's one tile would fill the grid and not be below the minimum.
            f.wait_for("document.getElementById('live-grid').dataset.belowMinimum === 'false'")
                .await
                .unwrap();
            assert_eq!(
                eval(f, "document.getElementById('live-grid').dataset.visible").await,
                "2",
                "the defaults, not the first user's one tile"
            );
            f.world().stop_answering_503_on(PREFERENCES);
            press(f, "nav.nav a[href='/settings']").await;
            ready(f, "settings").await;
            assert_eq!(typed(f).await, json!(["8", "320", "180", "10", "2"]));
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The largest figures the server can send arrive exact: nothing goes through a JavaScript number.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_largest_figures_are_shown_exact() {
    tokio::time::timeout(GUARD, async {
        let floor = MinFreePercent::new(10).unwrap();
        let space = VolumeSpace {
            capacity_bytes: u64::MAX,
            free_bytes: u64::MAX - 1,
        };
        let mut s = StorageSnapshot::initial();
        s.hot = TierStatus::new(
            floor,
            Some(VolumeStatus::new(space, floor)),
            u64::MAX,
            None,
            None,
        );
        s.archive_condition = ArchiveCondition::Available;
        s.quarantined_total = u64::MAX;
        s.last_tick = Some(Timestamp::from_unix_millis(START_UNIX_MS));
        let f = start(world().with_storage(s)).await;
        f.run(async |f| {
            open_settings(f).await;
            let facts = eval(
                f,
                "[...document.querySelectorAll('#settings-storage dd')].map((d) => d.textContent)",
            )
            .await;
            let max = "18,446,744,073,709,551,615";
            assert_eq!(facts[0], json!(format!("15.9 EiB ({max} bytes)")));
            assert_eq!(facts[1], "1 byte");
            assert_eq!(facts[2], "15.9 EiB (18,446,744,073,709,551,614 bytes)");
            assert_eq!(facts[6], json!(max));
            assert_eq!(facts[7], "Not known", "rows without an edge");
            assert!(
                facts
                    .as_array()
                    .unwrap()
                    .contains(&json!(format!("{max} since the service started")))
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
