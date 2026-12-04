//! Adversary round 2 (#285): the public futures must be `Send`, so a caller can `tokio::spawn` a launch
//! or a teardown (for example to bound it, or to run browsers on a multi-thread runtime). These are
//! compile-time checks: the functions are never called.

use wardenlens_e2e::Browser;

fn assert_send<T: Send>(t: T) -> T {
    t
}

/// `Browser::teardown()` is spawnable.
#[expect(dead_code, reason = "a compile-time check only")]
fn adv2_teardown_future_is_send(b: Browser) {
    drop(assert_send(b.teardown()));
}

/// `Browser::launch()` is spawnable.
#[expect(dead_code, reason = "a compile-time check only")]
fn adv2_launch_future_is_send() {
    drop(assert_send(async {
        let permit = wardenlens_e2e::BrowserPermit::acquire().await?;
        Browser::launch(permit).await
    }));
}

#[test]
fn adv2_the_public_futures_are_send() {
    // The checks above are the test; reaching here means they compiled.
}

/// `Session::navigate`, `Session::evaluate` and `Cdp::send` are spawnable.
#[expect(
    dead_code,
    clippy::needless_pass_by_value,
    reason = "a compile-time check only; the session is taken by value like the other checks' arguments"
)]
fn adv2_session_futures_are_send(s: wardenlens_e2e::Session) {
    drop(assert_send(s.navigate("http://127.0.0.1:1/")));
    drop(assert_send(s.evaluate("1")));
    drop(assert_send(s.cdp().send(
        None,
        "Browser.getVersion",
        serde_json::json!({}),
    )));
}
