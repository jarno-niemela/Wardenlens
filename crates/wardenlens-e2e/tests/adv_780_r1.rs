//! Adversarial browser tests for task #780 (the Cameras page and `/archive/<id>`), round 1. Loopback only, an ephemeral port,
//! synthetic cameras, no sleeps: every wait is a condition on the page, and a response is held by a promise the test releases.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Run, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const ROUTE: &str = "/api/v1/cameras";

fn world() -> World {
    let run = [Run {
        ago_ms: 1_800_000,
        segments: 30,
    }];
    ["cam-a", "cam-b", "cam-c"]
        .into_iter()
        .fold(
            World::new().with_user("viewer-1", Role::Viewer).unwrap(),
            |w, id| w.with_camera(id, &format!("Name {id}")).unwrap(),
        )
        .with_recordings("cam-b", &run)
        .unwrap()
        .with_recordings("cam-c", &run)
        .unwrap()
}

async fn start(world: World) -> Fixture {
    let hub = LiveHub::new().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    Fixture::start_live(world, dist::load_default().unwrap(), live)
        .await
        .unwrap()
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn ready(f: &Fixture, route: &str) {
    f.wait_for(&format!("{READY} === '{route}'")).await.unwrap();
}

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

async fn open_cameras(f: &Fixture) {
    sign_in(f).await;
    f.set_view(1280, Theme::Light).await.unwrap();
    f.open("/cameras").await.unwrap();
    ready(f, "cameras").await;
}

/// Follows the Archive link of `id` on the Cameras page and waits until the page shows a camera.
async fn follow_archive(f: &Fixture, id: &str) {
    let link = format!("li[data-camera-id=\"{id}\"] [data-hook=\"camera-archive\"]");
    click(&f.page(), f.browser().layers(), &link).await;
    f.wait_for(&format!(
        "location.pathname === '/archive/{id}' && {READY} === 'archive' && document.getElementById('archive-page')?.dataset.cameraId === '{id}'"
    ))
    .await
    .unwrap();
}

/// Back to the Cameras page through the navigation.
async fn nav_cameras(f: &Fixture) {
    click(
        &f.page(),
        f.browser().layers(),
        "nav.nav a[href='/cameras']",
    )
    .await;
    f.wait_for(&format!(
        "location.pathname === '/cameras' && {READY} === 'cameras'"
    ))
    .await
    .unwrap();
}

/// Steps `by` entries in the history and returns the camera shown once the address is `path`, the page is ready and a few
/// frames have been drawn (so a page that follows the address has done so).
async fn step(f: &Fixture, by: i32, path: &str) -> Value {
    eval(
        f,
        &format!("(() => {{ history.go({by}); return true; }})()"),
    )
    .await;
    f.wait_for(&format!(
        "location.pathname === '{path}' && {READY} === 'archive' && !!document.getElementById('archive-page')?.dataset.cameraId"
    ))
    .await
    .unwrap();
    f.page()
        .evaluate_awaited("(async () => { for (let i = 0; i < 10; i++) await new Promise((r) => requestAnimationFrame(r)); return true; })()")
        .await
        .unwrap();
    f.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
    eval(
        f,
        "document.getElementById('archive-page').dataset.cameraId",
    )
    .await
}

/// The browser's back menu from one camera's archive to another's: the address names a camera and the page shows that one.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_history_step_between_two_archive_links_shows_the_camera_of_the_address() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_cameras(f).await;
            follow_archive(f, "cam-b").await;
            nav_cameras(f).await;
            follow_archive(f, "cam-c").await;
            // One step at a time works: the Cameras page is between them.
            assert_eq!(step(f, -2, "/archive/cam-b").await, "cam-b", "two back");
            assert_eq!(step(f, 2, "/archive/cam-c").await, "cam-c", "two forward");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// What the Archive page left for the way back from the player of one camera does not override the address of another.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_history_step_from_the_player_to_another_archive_link_shows_that_camera() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_cameras(f).await;
            follow_archive(f, "cam-b").await;
            nav_cameras(f).await;
            follow_archive(f, "cam-c").await;
            let play = "#archive-spans li a.archive-play";
            f.wait_for(&format!("!!document.querySelector('{play}')"))
                .await
                .unwrap();
            eval(f, &format!("(() => {{ document.querySelector('{play}').scrollIntoView(); return true; }})()")).await;
            click(&f.page(), f.browser().layers(), play).await;
            f.wait_for("location.pathname === '/live/cam-c' && location.search.startsWith('?t=')")
                .await
                .unwrap();
            assert_eq!(step(f, -3, "/archive/cam-b").await, "cam-b");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A `401` on a linked archive goes to the login page and, after the real form, back to that camera's archive.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_login_returns_to_the_linked_cameras_archive() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            f.open("/archive/cam-c").await.unwrap();
            ready(f, "login").await;
            assert_eq!(
                eval(f, "location.pathname + location.search").await,
                "/login?next=%2Farchive%2Fcam-c"
            );
            let body = json!({ "username": "viewer-1", "password": password() }).to_string();
            f.page()
                .evaluate_awaited(&format!("fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.status)"))
                .await
                .unwrap();
            // The same address with a session: the guard follows `next`.
            f.open("/login?next=%2Farchive%2Fcam-c").await.unwrap();
            f.wait_for(&format!("location.pathname === '/archive/cam-c' && {READY} === 'archive' && document.getElementById('archive-page')?.dataset.cameraId === 'cam-c'"))
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// Names that look like markup, right-to-left text and a name with no break are text, in the card and in the links' names,
/// and nothing overflows at the narrowest width.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn hostile_names_are_text_and_do_not_overflow() {
    let names = [
        "<img src=x onerror=\"window.__hit=1\">".to_owned(),
        "a\"><script>window.__hit=1</script></h2></li>".to_owned(),
        "\u{5e9}\u{5dc}\u{5d5}\u{5dd} &amp; {{x}}".to_owned(),
        "W".repeat(128),
    ];
    tokio::time::timeout(GUARD, async {
        let world = names.iter().zip(["c-1", "c-2", "c-3", "c-4"]).fold(
            World::new().with_user("viewer-1", Role::Viewer).unwrap(),
            |w, (name, id)| w.with_camera(id, name).unwrap(),
        );
        let f = start(world).await;
        f.run(async |f| {
            open_cameras(f).await;
            f.set_view(360, Theme::Light).await.unwrap();
            ready(f, "cameras").await;
            let got = eval(f, "(() => { const c = [...document.querySelectorAll('#cameras-list > li')]; return { names: c.map((x) => x.querySelector('h2').textContent), labels: c.map((x) => x.querySelector('[data-hook=\"camera-archive\"]').getAttribute('aria-label')), hit: window.__hit ?? null, bad: document.querySelectorAll('#cameras-page img, #cameras-page script').length, overflow: document.documentElement.scrollWidth > innerWidth }; })()").await;
            let labels: Vec<String> = names.iter().map(|n| format!("Archive: {n}")).collect();
            assert_eq!(
                got,
                json!({ "names": names, "labels": labels, "hit": null, "bad": 0, "overflow": false })
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The list answers after the user has left the page: nothing breaks, and the next visit reads the list again. A session that
/// ended meanwhile is found by the retry of a failed list.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_late_answer_is_harmless_and_a_401_on_the_retry_goes_to_login() {
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            sign_in(f).await;
            f.set_view(1280, Theme::Light).await.unwrap();
            f.open("/settings").await.unwrap();
            ready(f, "settings").await;
            eval(f, "(() => { window.__errors = []; const e = console.error; console.error = (...a) => { window.__errors.push(a.map(String).join(' ')); e.apply(console, a); }; window.addEventListener('error', (x) => window.__errors.push(x.message)); const real = window.fetch; window.__held = 0; window.__done = 0; const gate = new Promise((r) => { window.__release = r; }); window.fetch = (i, o) => { const u = typeof i === 'string' ? i : i.url; if (new URL(u, location.href).pathname === '/api/v1/cameras' && window.__held === 0) { window.__held = 1; return gate.then(() => real(i, o)).then((r) => { window.__done = 1; return r; }); } return real(i, o); }; return true; })()").await;
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/cameras']").await;
            f.wait_for("window.__held === 1 && document.getElementById('cameras-notice')?.dataset.notice === 'loading'").await.unwrap();
            assert_eq!(eval(f, READY).await, Value::Null, "not ready while it loads");
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/settings']").await;
            ready(f, "settings").await;
            eval(f, "(() => { window.__release(); return true; })()").await;
            f.wait_for("window.__done === 1").await.unwrap();
            f.world().answer_503_on(ROUTE);
            click(&f.page(), f.browser().layers(), "nav.nav a[href='/cameras']").await;
            f.wait_for(&format!("{READY} === 'cameras' && !!document.getElementById('cameras-retry')")).await.unwrap();
            assert_eq!(eval(f, "window.__errors").await, json!([]));
            f.world().stop_answering_503_on(ROUTE);
            f.world().answer_401_on(ROUTE);
            click(&f.page(), f.browser().layers(), "#cameras-retry").await;
            ready(f, "login").await;
            assert_eq!(eval(f, "location.search").await, "?next=%2Fcameras");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// An address that names no camera of the list opens the first one with no script error, one step back and forward over the
/// Cameras page keeps the linked camera, and the navigation marks Archive as current on a linked archive.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn an_unknown_id_opens_the_first_camera_and_single_steps_keep_the_linked_one() {
    let first = format!(
        "{READY} === 'archive' && document.getElementById('archive-page')?.dataset.cameraId === 'cam-a'"
    );
    let longest = "a".repeat(64);
    tokio::time::timeout(GUARD, async {
        let f = start(world()).await;
        f.run(async |f| {
            open_cameras(f).await;
            for id in ["nope", "CAM-C", "cam-c~", "cam-c/2026-01-15", &longest] {
                f.open(&format!("/archive/{id}")).await.unwrap();
                f.wait_for(&first).await.unwrap();
            }
            f.open("/cameras").await.unwrap();
            ready(f, "cameras").await;
            follow_archive(f, "cam-c").await;
            assert_eq!(
                eval(f, "[...document.querySelectorAll('nav.nav a[aria-current]')].map((a) => a.getAttribute('href'))").await,
                json!(["/archive"])
            );
            eval(f, "(() => { history.back(); return true; })()").await;
            f.wait_for(&format!("location.pathname === '/cameras' && {READY} === 'cameras'"))
                .await
                .unwrap();
            assert_eq!(step(f, 1, "/archive/cam-c").await, "cam-c");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
