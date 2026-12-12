//! #542: a `GET` the server answers `403 csrf_failed` once recovers without a visible error, through the real Leptos bundle
//! in a real Chrome and the real `wardenlens-api` routes. The fake server answers the camera list of Live
//! `403 csrf_failed` once (`World::answer_csrf_failed_once_on`, as a rotated CSRF key would); the page re-fetches the
//! session bootstrap once, repeats the camera list once, and Live shows its tile as if nothing had happened (ADR 0009
//! section 3.2 and 4.3).
//!
//! The assertions wait on the page (the tile appears) and read the server's request log, never a sleep.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so the test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const CAMERAS: &str = "/api/v1/cameras";
const SESSION: &str = "/api/v1/session";

/// Signs in through the real login route from the page's own origin; the browser keeps the cookie.
async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('{SESSION}', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_get_answered_csrf_failed_once_recovers_and_the_page_shows_no_error() {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-sub", "Front door")
            .unwrap();
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world, dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let before = f.world().requests().len();
            f.world().answer_csrf_failed_once_on(CAMERAS);
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            // The tile of the camera is there: the list the page asked for twice was read, the second time.
            f.wait_for("!!document.querySelector('.live-tile[data-camera-id=\"cam-sub\"]')")
                .await
                .unwrap();
            let asked: Vec<(String, bool)> = f.world().requests_with_csrf()[before..]
                .iter()
                .map(|(r, csrf)| (r.split('?').next().unwrap_or("").to_owned(), *csrf))
                .filter(|(p, _)| p == CAMERAS || p == SESSION)
                .collect();
            // The sequence starts with the page's own bootstrap read (it has no token yet, so no header), the camera list
            // (answered csrf_failed), the one bootstrap re-fetch, the one repeat: each of the last three carries the CSRF
            // header (ADR 0009 section 4.3, #666). Live's own 10 s camera refresh may add CAMERAS entries after that when
            // the tile wait is slow under load, so only CAMERAS may follow. A second SESSION (an extra re-fetch) fails
            // either the prefix (if it comes before the repeat) or the tail check (if it comes after it).
            let expected = [
                (SESSION, false),
                (CAMERAS, true),
                (SESSION, true),
                (CAMERAS, true),
            ];
            assert!(
                asked.starts_with(&expected.map(|(p, csrf)| (p.to_owned(), csrf))),
                "the page's bootstrap, the camera list, the one re-fetch, the one repeat: {asked:?}"
            );
            assert!(
                asked[expected.len()..]
                    .iter()
                    .all(|(p, csrf)| p == CAMERAS && *csrf),
                "only further camera-list refreshes (with the header) may follow: {asked:?}"
            );
            assert_eq!(
                f.page()
                    .evaluate("location.pathname")
                    .await
                    .unwrap()
                    .as_str(),
                Some("/live"),
                "still on Live"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
