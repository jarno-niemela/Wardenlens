//! Helpers of the planted browser tests (ADR 0011 section 3). Every test here needs a Chrome, so it is
//! `#[ignore]`d and run by `scripts/gate-ui`. Loopback only, ephemeral ports (never 8080); "foreign" is a
//! stand-in listener on `127.0.0.2`, never a real address.

#![expect(
    dead_code,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "each test binary uses some of these helpers; they are not #[test] fns, so clippy.toml's in-test allowances do not reach them"
)]

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};
use wardenlens_e2e::error::Error;
use wardenlens_e2e::{Fixture, Session, World, synthetic_bundle};

/// The per-test hang guard (TEST-5 (a)); it starts when the browser permit is taken.
pub(crate) const GUARD: Duration = Duration::from_secs(60);

/// The one stylesheet of every planted page: **no font is installed in the harness yet**, so text has no
/// width and an element with only text cannot be clicked; `.hit` gives a click target a size. The
/// production CSP refuses `style=` attributes, so the size comes from a linked stylesheet.
const CSS: &str = ".hit { display: block; width: 120px; height: 40px; }";

/// A page: `body` as the document body, and `script` as the one script it loads (so the production CSP,
/// `script-src 'self'`, admits it), with the stylesheet [`CSS`]. The router serves it with the real
/// headers.
pub(crate) fn page(body: &str, script: &str) -> wardenlens_api::UiAssets {
    synthetic_bundle(
        |paths| {
            format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>planted</title><link rel=\"stylesheet\" href=\"{}\"></head><body>{body}<script src=\"{}\"></script></body></html>",
                paths[1], paths[0]
            )
        },
        &[
            ("planted", "js", script.as_bytes()),
            ("planted", "css", CSS.as_bytes()),
        ],
    )
    .unwrap()
}

/// A fixture serving `page(body, script)` over a world with one synthetic user.
pub(crate) async fn fixture(body: &str, script: &str) -> Fixture {
    let world = World::new()
        .with_user("viewer-1", wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, page(body, script)).await.unwrap()
}

/// The parent environment of the process reduced to the three variables the launch reads, plus `extra`.
pub(crate) fn parent_env(extra: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["PATH", "WARDENLENS_CHROME", "TMPDIR"] {
        if let Some(v) = std::env::var_os(key) {
            env.insert(key.to_owned(), v.to_string_lossy().into_owned());
        }
    }
    for (k, v) in extra {
        env.insert((*k).to_owned(), (*v).to_owned());
    }
    env
}

/// Evaluates `expression` and waits for the promise it returns (`awaitPromise`), returning its value.
pub(crate) async fn evaluate_promise(session: &Session, expression: &str) -> Value {
    let result = session
        .send(
            "Runtime.evaluate",
            json!({ "expression": expression, "awaitPromise": true, "returnByValue": true }),
        )
        .await
        .unwrap();
    assert!(
        result.get("exceptionDetails").is_none(),
        "{expression:?} threw: {result}"
    );
    result["result"]["value"].clone()
}

/// The page's `window.__done` promise: every planted script resolves it when its behaviour has played out
/// (a socket closed, a rejection settled), so no test sleeps.
pub(crate) async fn done(session: &Session) -> Value {
    evaluate_promise(session, "window.__done").await
}

/// Left-clicks the centre of the element `selector` with real input events (`Input.dispatchMouseEvent`),
/// so the click carries a user gesture.
pub(crate) async fn click(session: &Session, selector: &str) {
    let rect = session
        .evaluate(&format!(
            "(() => {{ const r = document.querySelector({selector:?}).getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()"
        ))
        .await
        .unwrap();
    let (x, y) = (rect[0].as_f64().unwrap(), rect[1].as_f64().unwrap());
    for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
        session
            .send(
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
            )
            .await
            .unwrap();
    }
}

/// The failure message of an end-of-test check that must have failed.
pub(crate) fn failure(result: Result<(), Error>) -> String {
    match result {
        Err(e) => e.to_string(),
        Ok(()) => panic!("the test passed, but the layers must have failed it"),
    }
}

/// Asserts that every case of `r` named in `cases` was rejected by the wrapper with a `TypeError`.
pub(crate) fn assert_rejected(r: &serde_json::Value, cases: &[&str]) {
    for case in cases {
        let got = r[*case].as_str().unwrap();
        assert!(
            got.starts_with("TypeError: wl: "),
            "{case} was not rejected by the wrapper: {got}"
        );
    }
}
