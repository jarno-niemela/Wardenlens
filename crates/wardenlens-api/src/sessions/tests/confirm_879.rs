//! The password asked again (ADR 0020 sections 4 and 5, #879): the fresh check and the own
//! password, over the whole router.

use super::layer_293::{full_app, to};
use super::*;
use crate::access::ROUTES;

pub(super) const VERIFY: &str = "/api/v1/session/verify";
const OWN: &str = "/api/v1/me/password";
const NEW_PW: &str = "synthetic-new-pass-34";

fn verify(l: &Login, pw: &str) -> Req {
    let body = serde_json::json!({ "password": pw }).to_string();
    unsafe_headers(req(Method::POST, VERIFY), l).json(&body)
}

fn own(l: &Login, current: &str, new: &str) -> Req {
    let body = serde_json::json!({
        "current": current, "new": new, "remove_passkeys": false, "revoke_keys": true,
    });
    unsafe_headers(req(Method::POST, OWN), l).json(&body.to_string())
}

pub(super) async fn error_of(resp: Response<Body>) -> (u16, String) {
    let status = resp.status().as_u16();
    let code = json_of(resp).await["error"].as_str().unwrap().to_owned();
    (status, code)
}

fn refused(status: u16, code: &str) -> (u16, String) {
    (status, code.to_owned())
}

/// The bootstrap status with this cookie.
async fn alive(app: &Router, l: &Login) -> StatusCode {
    to(app, with_session(req(Method::GET, "/api/v1/session"), l))
        .await
        .status()
}

/// The session an answer starts.
async fn session_from(resp: Response<Body>) -> (Login, Value) {
    let cookie = set_cookies(&resp).remove(0);
    let value = cookie.split(';').next().unwrap().split_once('=').unwrap().1;
    let cookie_value = value.to_owned();
    let body = json_of(resp).await;
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();
    (Login { cookie_value, csrf }, body)
}

/// Whether `token` passes as a fresh check of `l`, seen at a route that needs one: `404` for an
/// unknown user, `403` without the check.
pub(super) async fn is_fresh(app: &Router, l: &Login, token: &str) -> bool {
    let r =
        unsafe_headers(req(Method::DELETE, "/api/v1/users/999"), l).h("x-wardenlens-fresh", token);
    match error_of(to(app, r).await).await {
        (404, _) => true,
        (403, code) if code == "fresh_check_required" => false,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_right_password_gives_a_token_and_the_bootstrap_never_does() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let root = log_in(&h, "root").await;
    let resp = to(&app, verify(&root, PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[CACHE_CONTROL], "no-store");
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
    let body = json_of(resp).await;
    let token = body["fresh_token"].as_str().unwrap();
    assert_eq!((token.len(), &body["valid_secs"]), (43, &600.into()));
    assert_eq!(body.as_object().unwrap().len(), 2);
    assert!(is_fresh(&app, &root, token).await);
    let get = with_session(req(Method::GET, "/api/v1/session"), &root);
    let body = json_of(to(&app, get).await).await;
    assert_eq!(body.get("fresh"), None);
    assert_eq!(body["must_change_password"], false);
    // It belongs to the session, not to the user.
    let other = log_in(&h, "root").await;
    assert!(!is_fresh(&app, &other, token).await);
    // And it ends with it.
    let out = unsafe_headers(req(Method::DELETE, "/api/v1/session"), &root);
    assert_eq!(to(&app, out).await.status(), StatusCode::NO_CONTENT);
    assert!(!h.svc.fresh.is_fresh(
        &digest(&SessionId::parse(&root.cookie_value).unwrap()),
        &headers(token)
    ));
}

fn headers(token: &str) -> axum::http::HeaderMap {
    let mut h = axum::http::HeaderMap::new();
    h.insert(super::super::FRESH_HEADER, token.parse().unwrap());
    h
}

#[tokio::test]
async fn a_login_counts_as_a_fresh_check() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let (root, body) = session_from(send(&h, login_req("root", PW)).await).await;
    assert_eq!(body["fresh"]["valid_secs"], 600);
    let token = body["fresh"]["fresh_token"].as_str().unwrap();
    assert!(is_fresh(&app, &root, token).await);
}

/// The same counters as the login: whoever has a copied cookie gets no more guesses.
#[tokio::test]
async fn a_wrong_password_is_403_and_counts_like_a_failed_login() {
    for guess_own in [false, true] {
        let h = harness();
        let app = full_app(&h, ROUTES);
        let root = log_in(&h, "root").await;
        for n in 0..5 {
            let r = if guess_own {
                own(&root, "a-wrong-password", NEW_PW)
            } else {
                verify(&root, "a-wrong-password")
            };
            let got = error_of(to(&app, r).await).await;
            assert_eq!(got, refused(403, "verification_failed"), "{n}");
        }
        // Now neither way nor the login looks at a password, not even at the right one.
        let before = h.codec.verifications();
        for r in [
            verify(&root, PW),
            own(&root, PW, NEW_PW),
            login_req("root", PW),
        ] {
            let resp = to(&app, r).await;
            assert!(resp.headers().contains_key(RETRY_AFTER));
            assert_eq!(error_of(resp).await, refused(429, "too_many_attempts"));
        }
        assert_eq!(h.codec.verifications(), before);
        assert_eq!(alive(&app, &root).await, StatusCode::OK, "still logged in");
    }
}

/// A right password clears the counter, as at the login.
#[tokio::test]
async fn a_right_password_is_no_failure() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let root = log_in(&h, "root").await;
    for n in 0..12 {
        let resp = to(&app, verify(&root, PW)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{n}");
    }
}

#[tokio::test]
async fn the_bodies_are_bounded_and_exact() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let root = log_in(&h, "root").await;
    let good = format!(r#"{{"password":"{PW}"}}"#);
    let own_good =
        format!(r#"{{"current":"{PW}","new":"short","remove_passkeys":true,"revoke_keys":true}}"#);
    let sized = |body: &str, len: usize| format!("{body}{}", " ".repeat(len - body.len()));
    let mut cases = vec![
        (VERIFY, sized(&good, 8192), 200),
        (VERIFY, sized(&good, 8193), 413),
        (OWN, sized(&own_good, 1024), 422),
        (OWN, sized(&own_good, 1025), 413),
        (VERIFY, good.replace('}', r#","x":1}"#), 400),
        (OWN, own_good.replace('}', r#","x":1}"#), 400),
        (VERIFY, format!(r#"["{PW}"]"#), 400),
        (VERIFY, "{}".to_owned(), 400),
        (VERIFY, r#"{"password":null}"#.to_owned(), 400),
    ];
    // No field of the own password has a default.
    for field in ["current", "new", "remove_passkeys", "revoke_keys"] {
        let mut body: Value = serde_json::from_str(&own_good).unwrap();
        body.as_object_mut().unwrap().remove(field);
        cases.push((OWN, body.to_string(), 400));
    }
    for (uri, body, want) in cases {
        // A body refused after the head costs the peer one of its 20 failures; these are fewer.
        let r = unsafe_headers(req(Method::POST, uri), &root).json(&body);
        let got = to(&app, r).await.status().as_u16();
        assert_eq!(got, want, "{uri} {}", &body[..body.len().min(90)]);
    }
    let mut r = unsafe_headers(req(Method::POST, VERIFY), &root);
    r.body = good.into_bytes();
    r.length = true;
    assert_eq!(to(&app, r).await.status().as_u16(), 415);
}

/// Plain HTTP from another host carries no password, here as at the login.
#[tokio::test]
async fn no_password_over_plain_http_from_another_host() {
    let h = harness_with(
        Fake::default(),
        config(false, true, Environment::Production),
    );
    let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
    h.fake.add_user(2, "root", &hash, Role::Admin);
    let app = full_app(&h, ROUTES);
    let resp = send(&h, login_req("root", PW).peer("127.0.0.1:4000")).await;
    let (root, _) = session_from(resp).await;
    for r in [verify(&root, PW), own(&root, PW, NEW_PW)] {
        let got = error_of(to(&app, r).await).await;
        assert_eq!(got, refused(403, "insecure_transport"));
    }
    let resp = to(&app, verify(&root, PW).peer("127.0.0.1:4000")).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_own_password_ends_every_login_and_starts_one_for_this_page() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let here = log_in(&h, "root").await;
    let copied = log_in(&h, "root").await;
    let alice = log_in(&h, "alice").await;
    let checked = json_of(to(&app, verify(&here, PW)).await).await;
    h.fake.with(|d| d.users[1].must_change_password = true);
    let resp = to(&app, own(&here, PW, NEW_PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()[CACHE_CONTROL], "no-store");
    let (new, body) = session_from(resp).await;
    assert_eq!(body["user"]["name"], "root");
    assert_eq!(body["must_change_password"], false);
    assert_eq!(alive(&app, &here).await, StatusCode::UNAUTHORIZED);
    assert_eq!(alive(&app, &copied).await, StatusCode::UNAUTHORIZED);
    assert_eq!(alive(&app, &alice).await, StatusCode::OK);
    assert_eq!(alive(&app, &new).await, StatusCode::OK);
    // The new session has a fresh check, and the one of the old session is gone.
    let token = body["fresh"]["fresh_token"].as_str().unwrap();
    assert!(is_fresh(&app, &new, token).await);
    assert!(!h.svc.fresh.is_fresh(
        &digest(&SessionId::parse(&here.cookie_value).unwrap()),
        &headers(checked["fresh_token"].as_str().unwrap())
    ));
    let old = send(&h, login_req("root", PW)).await;
    assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
    let good = send(&h, login_req("root", NEW_PW)).await;
    assert_eq!(good.status(), StatusCode::OK);
}

/// The hash that is about to be replaced is not made anew at the present cost first.
#[tokio::test]
async fn an_own_password_does_not_upgrade_the_hash_that_it_replaces() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    h.fake.with(|d| d.users[0].password_hash = old_cost_hash());
    let resp = to(&app, own(&alice, PW, NEW_PW)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(h.fake.with(|d| d.rehashes), 0);
}

/// A password that cannot be the new one costs no hash and no guess, whatever `current` is.
#[tokio::test]
async fn an_unusable_new_password_is_422_before_any_password_is_looked_at() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
    h.fake.add_user(3, "a-long-user-name", &hash, Role::Viewer);
    let l = log_in(&h, "a-long-user-name").await;
    let before = h.codec.verifications();
    let long = "x".repeat(257);
    // More than the 20 failures a peer may have.
    for _ in 0..5 {
        for new in [
            "elevenbytes",
            &long,
            "with-a-\0-nul-byte",
            "a-long-user-name",
            PW,
        ] {
            let got = error_of(to(&app, own(&l, PW, new)).await).await;
            assert_eq!(got, refused(422, "invalid_password"), "{new:?}");
        }
    }
    assert_eq!(h.codec.verifications(), before);
    assert_eq!(alive(&app, &l).await, StatusCode::OK);
    assert_eq!(to(&app, own(&l, PW, NEW_PW)).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_wrong_current_password_and_a_failing_store_change_nothing() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let root = log_in(&h, "root").await;
    let stored = |h: &Harness| {
        h.fake
            .with(|d| d.users[1].password_hash.expose().to_owned())
    };
    let before = stored(&h);
    let got = error_of(to(&app, own(&root, "a-wrong-password", NEW_PW)).await).await;
    assert_eq!(got, refused(403, "verification_failed"));
    h.fake.with(|d| d.fail_insert = true);
    let got = error_of(to(&app, own(&root, PW, NEW_PW)).await).await;
    assert_eq!(got, refused(503, "unavailable"));
    assert_eq!(stored(&h), before);
    assert_eq!(alive(&app, &root).await, StatusCode::OK);
}

/// ADR 0020 section 4: an own change that is still hashing cannot undo what an admin did meanwhile.
#[tokio::test]
async fn an_own_password_still_hashing_cannot_undo_an_admins_reset() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    h.codec.probe.close_gate();
    let running = h.codec.probe.running();
    assert_eq!(running, 0);
    let request = {
        let (app, r) = (app.clone(), own(&alice, PW, NEW_PW));
        tokio::spawn(async move { to(&app, r).await })
    };
    let codec = h.codec.clone();
    tokio::task::spawn_blocking(move || codec.probe.wait_running(1))
        .await
        .unwrap();
    // The admin's reset, as the store makes it; the session stays here on purpose, so that only
    // the time of the password can tell.
    let reset = h
        .codec
        .hash(&SecretString::from("synthetic-reset-56".to_owned()))
        .unwrap();
    let now = UnixMs::new(T0).unwrap();
    h.fake.with(|d| d.users[0].set_password(&reset, true, now));
    h.codec.probe.open_gate();
    let resp = request.await.unwrap();
    assert_eq!(error_of(resp).await, refused(401, "unauthorized"));
    h.fake.with(|d| {
        assert_eq!(d.users[0].password_hash.expose(), reset.expose());
        assert!(d.users[0].must_change_password);
    });
}
