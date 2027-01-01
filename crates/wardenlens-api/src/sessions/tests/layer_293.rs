//! The one authentication layer over the whole router (ADR 0009 section 6, #293): the route table
//! against the router, the role matrix, the cookie rules, the session lifetime and bearer callers
//! (over a small token store defined below). The public-API adversary tests are in
//! `tests/layer_adversary_293.rs`.

use std::collections::BTreeSet;

use axum::http::header::ALLOW;
use std::sync::Mutex;

use super::*;
use crate::access::{Access, Head, ROUTES, Row};
use crate::tests::{capture, captured};

pub(super) fn full_app(h: &Harness, table: &'static [Row]) -> Router {
    crate::tests::router_with_extra(crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: Some(routes_shared(h.svc.clone())),
        table,
    })
}

fn leak(rows: Vec<Row>) -> &'static [Row] {
    Box::leak(rows.into_boxed_slice())
}

pub(super) fn concrete(path: &str) -> &'static str {
    Box::leak(path.replace("{id}", "x").into_boxed_str())
}

pub(super) async fn to(app: &Router, r: Req) -> Response<Body> {
    app.clone().oneshot(r.build()).await.unwrap()
}

async fn error_of(resp: Response<Body>) -> (StatusCode, String) {
    let status = resp.status();
    (status, body_of(resp).await)
}

/// The headers a cookie caller sends with an unsafe request.
fn full_headers(r: Req, l: &Login) -> Req {
    unsafe_headers(r, l)
}

// ---- the table against the router --------------------------------------------------------------

#[tokio::test]
async fn the_documented_routes_and_the_table_are_the_same_set() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let doc = json_of(
        to(
            &app,
            with_session(req(Method::GET, "/api/v1/openapi.json"), &alice),
        )
        .await,
    )
    .await;
    let mut documented = BTreeSet::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in item.as_object().unwrap().keys() {
            documented.insert((method.to_ascii_uppercase(), path.clone()));
        }
    }
    let table: BTreeSet<(String, String)> = ROUTES
        .iter()
        .map(|r| (r.method.as_str().to_owned(), r.path.to_owned()))
        .collect();
    // A route without a row, and a row without a route, are each listed by name.
    let missing: Vec<_> = documented.difference(&table).collect();
    let stale: Vec<_> = table.difference(&documented).collect();
    assert!(
        missing.is_empty(),
        "routes without a table row: {missing:?}"
    );
    assert!(stale.is_empty(), "table rows without a route: {stale:?}");
    assert!(!documented.is_empty());
}

#[tokio::test]
async fn without_a_credential_every_row_is_401_except_the_public_ones() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    for r in ROUTES {
        let resp = to(
            &app,
            req(r.method.clone(), concrete(r.path)).h("origin", ORIGIN_OK),
        )
        .await;
        if r.access == Access::Public {
            assert_ne!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{} {}",
                r.method,
                r.path
            );
        } else {
            let (status, body) = error_of(resp).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{} {}", r.method, r.path);
            assert_eq!(
                body, r#"{"error":"unauthorized"}"#,
                "{} {}",
                r.method, r.path
            );
        }
    }
}

#[tokio::test]
async fn a_viewer_is_403_on_admin_rows_and_an_admin_passes() {
    // Every viewer row becomes an admin row: the real table has none yet (ADR 0012 adds them).
    let rows: Vec<Row> = ROUTES
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if r.access == Access::Viewer {
                r.access = Access::Admin;
            }
            r
        })
        .collect();
    let admin_rows: Vec<Row> = rows
        .iter()
        .filter(|r| r.access == Access::Admin)
        .cloned()
        .collect();
    assert!(admin_rows.len() >= 5);
    let h = harness();
    let app = full_app(&h, leak(rows));
    let viewer = log_in(&h, "alice").await;
    let admin = log_in(&h, "root").await;
    for r in &admin_rows {
        let uri = concrete(r.path);
        // Origin and CSRF on every request, so only the role can refuse.
        let (status, body) =
            error_of(to(&app, full_headers(req(r.method.clone(), uri), &viewer)).await).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "viewer {} {}",
            r.method,
            r.path
        );
        assert_eq!(body, r#"{"error":"forbidden"}"#);
        let resp = to(&app, full_headers(req(r.method.clone(), uri), &admin)).await;
        assert!(
            ![StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN].contains(&resp.status()),
            "admin {} {} -> {}",
            r.method,
            r.path,
            resp.status()
        );
    }
}

#[tokio::test]
async fn a_matched_route_without_a_row_is_403_never_viewer_by_default() {
    let rows: Vec<Row> = ROUTES
        .iter()
        .filter(|r| r.path != "/api/v1/cameras")
        .cloned()
        .collect();
    let h = harness();
    let app = full_app(&h, leak(rows));
    let alice = log_in(&h, "alice").await;
    let (status, body) = error_of(
        to(
            &app,
            with_session(req(Method::GET, "/api/v1/cameras"), &alice),
        )
        .await,
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"forbidden"}"#)
    );
    // A path the router does not have is still a 404 after authentication, and 401 before it.
    let (status, _) = error_of(
        to(
            &app,
            with_session(req(Method::GET, "/api/v1/no-such"), &alice),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = error_of(to(&app, req(Method::GET, "/api/v1/no-such")).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_unlisted_method_is_405_with_allow_after_authentication_and_401_before() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let resp = to(
        &app,
        with_session(req(Method::PATCH, "/api/v1/cameras"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.headers()[ALLOW], "GET, HEAD");
    assert_eq!(body_of(resp).await, r#"{"error":"method_not_allowed"}"#);
    let resp = to(
        &app,
        with_session(req(Method::PATCH, "/api/v1/session"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.headers()[ALLOW], "POST, GET, HEAD, DELETE");
    // Without a credential the same request learns nothing but 401 (the session path has
    // authenticated rows), and the all-public health path says 405 to anyone.
    let (status, _) = error_of(
        to(
            &app,
            req(Method::PATCH, "/api/v1/session").h("origin", ORIGIN_OK),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = error_of(to(&app, req(Method::PATCH, "/api/v1/cameras")).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let resp = to(&app, req(Method::POST, "/api/v1/health")).await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn a_head_has_the_verdict_of_its_get_row() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let (status, _) = error_of(to(&app, req(Method::HEAD, "/api/v1/cameras")).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let resp = to(
        &app,
        with_session(req(Method::HEAD, "/api/v1/cameras"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // The media GET row needs the CSRF header, so its HEAD does too.
    let (status, body) = error_of(
        to(
            &app,
            with_session(req(Method::HEAD, "/api/v1/recordings/x/file"), &alice),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.is_empty() || body.contains("csrf_failed"), "{body}");
    // A session-only row stays session-only for HEAD: no token exists here, so check the verdict.
    let (status, _) = error_of(to(&app, req(Method::HEAD, "/api/v1/session")).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_head_on_a_row_that_rejects_it_is_405_before_the_handler() {
    let rows: Vec<Row> = ROUTES
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if r.path == "/api/v1/cameras" {
                r.head = Head::Reject;
            }
            r
        })
        .collect();
    let h = harness();
    let app = full_app(&h, leak(rows));
    let alice = log_in(&h, "alice").await;
    let resp = to(
        &app,
        with_session(req(Method::HEAD, "/api/v1/cameras"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(resp.headers()[ALLOW], "GET");
    // GET is unaffected.
    let resp = to(
        &app,
        with_session(req(Method::GET, "/api/v1/cameras"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

// ---- cookie callers: Sec-Fetch-Site, Origin, CSRF -------------------------------------------------

const PUT_PREFS: &str = "/api/v1/me/preferences";

fn put_prefs(l: &Login) -> Req {
    with_session(req(Method::PUT, PUT_PREFS), l).json("{}")
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of refused requests")]
async fn a_cookie_post_needs_origin_then_the_csrf_header() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let bob_like = log_in(&h, "root").await;
    // Passes with everything right.
    let ok = put_prefs(&alice)
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", alice.csrf.clone());
    assert_eq!(to(&app, ok).await.status(), StatusCode::OK);
    let cases: Vec<(&str, Req, &str)> = vec![
        (
            "no CSRF header",
            put_prefs(&alice).h("origin", ORIGIN_OK),
            "csrf_failed",
        ),
        (
            "wrong CSRF header",
            put_prefs(&alice)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", "A".repeat(43)),
            "csrf_failed",
        ),
        (
            "the CSRF token of another session",
            put_prefs(&alice)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", bob_like.csrf.clone()),
            "csrf_failed",
        ),
        (
            "two CSRF headers",
            put_prefs(&alice)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", alice.csrf.clone())
                .h("x-wardenlens-csrf", alice.csrf.clone()),
            "csrf_failed",
        ),
        (
            "a foreign Origin",
            put_prefs(&alice)
                .h("origin", "https://evil.example")
                .h("x-wardenlens-csrf", alice.csrf.clone()),
            "origin_not_allowed",
        ),
        (
            "no Origin",
            put_prefs(&alice).h("x-wardenlens-csrf", alice.csrf.clone()),
            "origin_not_allowed",
        ),
        (
            "Origin null",
            put_prefs(&alice)
                .h("origin", "null")
                .h("x-wardenlens-csrf", alice.csrf.clone()),
            "origin_not_allowed",
        ),
        (
            "two Origin headers",
            put_prefs(&alice)
                .h("origin", ORIGIN_OK)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", alice.csrf.clone()),
            "origin_not_allowed",
        ),
        (
            "a bad Origin and a bad CSRF header: Origin is judged first",
            put_prefs(&alice).h("origin", "https://evil.example"),
            "origin_not_allowed",
        ),
        (
            "same-site",
            put_prefs(&alice)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", alice.csrf.clone())
                .h("sec-fetch-site", "same-site"),
            "csrf_failed",
        ),
        (
            "cross-site",
            put_prefs(&alice)
                .h("origin", ORIGIN_OK)
                .h("x-wardenlens-csrf", alice.csrf.clone())
                .h("sec-fetch-site", "cross-site"),
            "csrf_failed",
        ),
    ];
    for (what, r, code) in cases {
        let (status, body) = error_of(to(&app, r).await).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{what}");
        assert_eq!(body, format!(r#"{{"error":"{code}"}}"#), "{what}");
    }
    // same-origin and none are accepted.
    for site in ["same-origin", "none"] {
        let r = put_prefs(&alice)
            .h("origin", ORIGIN_OK)
            .h("x-wardenlens-csrf", alice.csrf.clone())
            .h("sec-fetch-site", site);
        assert_eq!(to(&app, r).await.status(), StatusCode::OK, "{site}");
    }
}

#[tokio::test]
async fn a_refused_cookie_request_never_reaches_the_handler_or_keeps_the_session_alive() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let before = h.fake.with(|d| d.sessions[0].last_seen);
    h.clock.0.fetch_add(120_000, Ordering::SeqCst);
    // Refused: the preferences stay at their defaults and last_seen does not move.
    let bad = put_prefs(&alice)
        .h("origin", ORIGIN_OK)
        .json(r#"{"grid_max":9}"#);
    assert_eq!(to(&app, bad).await.status(), StatusCode::FORBIDDEN);
    let prefs = h.fake.with(|d| d.users[0].preferences);
    assert_eq!(prefs, UiPreferences::default());
    assert_eq!(h.fake.with(|d| d.sessions[0].last_seen), before);
    // An allowed one advances last_seen.
    let good = put_prefs(&alice)
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", alice.csrf.clone());
    assert_eq!(to(&app, good).await.status(), StatusCode::OK);
    assert!(h.fake.with(|d| d.sessions[0].last_seen) > before);
}

#[tokio::test]
async fn a_cookie_get_checks_origin_when_present_and_needs_no_csrf_header() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let get = || with_session(req(Method::GET, "/api/v1/cameras"), &alice);
    assert_eq!(to(&app, get()).await.status(), StatusCode::OK);
    assert_eq!(
        to(&app, get().h("origin", ORIGIN_OK)).await.status(),
        StatusCode::OK
    );
    for origin in [
        "https://evil.example",
        "null",
        "https://nvr.example/x",
        "http://nvr.example",
    ] {
        let (status, body) = error_of(to(&app, get().h("origin", origin)).await).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(body, r#"{"error":"origin_not_allowed"}"#, "{origin}");
    }
    let (status, body) = error_of(to(&app, get().h("sec-fetch-site", "cross-site")).await).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"csrf_failed"}"#)
    );
}

#[tokio::test]
async fn the_media_get_needs_the_csrf_header_from_a_cookie() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let media = || with_session(req(Method::GET, "/api/v1/recordings/x/file"), &alice);
    let (status, body) = error_of(to(&app, media()).await).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"csrf_failed"}"#)
    );
    let (status, _) =
        error_of(to(&app, media().h("x-wardenlens-csrf", "A".repeat(43))).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // With the token the layer lets it through; the handler then answers its own status.
    let resp = to(&app, media().h("x-wardenlens-csrf", alice.csrf.clone())).await;
    assert_ne!(resp.status(), StatusCode::FORBIDDEN);
    assert_ne!(resp.status(), StatusCode::UNAUTHORIZED);
}

// ---- the lifetime of a session ----------------------------------------------------------------------

fn clears_cookie(resp: &Response<Body>) -> bool {
    set_cookies(resp)
        .iter()
        .any(|c| c.starts_with("__Host-wl_session=;") && c.contains("Max-Age=0"))
}

#[tokio::test]
async fn an_expired_or_revoked_session_is_401_and_keeps_the_cookie() {
    let limits = short_limits();
    for (what, advance_ms, revoke) in [
        (
            "idle expiry",
            i64::try_from(limits.idle().as_millis()).unwrap(),
            false,
        ),
        (
            "absolute expiry",
            i64::try_from(limits.absolute().unwrap().as_millis()).unwrap(),
            false,
        ),
        ("revoked", 0, true),
    ] {
        let h = harness();
        let app = full_app(&h, ROUTES);
        let alice = log_in(&h, "alice").await;
        if revoke {
            h.fake.with(|d| d.sessions.clear());
        }
        h.clock.0.fetch_add(advance_ms, Ordering::SeqCst);
        // Every kind of row: a public one ignores the cookie, the others refuse it.
        for r in ROUTES.iter().filter(|r| r.access != Access::Public) {
            let resp = to(
                &app,
                full_headers(req(r.method.clone(), concrete(r.path)), &alice),
            )
            .await;
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{what} {} {}",
                r.method,
                r.path
            );
            assert!(
                !clears_cookie(&resp),
                "{what} {} {}: {:?}",
                r.method,
                r.path,
                set_cookies(&resp)
            );
        }
    }
}

#[tokio::test]
async fn one_millisecond_before_the_idle_limit_the_session_still_works() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let idle = i64::try_from(short_limits().idle().as_millis()).unwrap();
    h.clock.0.fetch_add(idle - 1, Ordering::SeqCst);
    let resp = to(
        &app,
        with_session(req(Method::GET, "/api/v1/cameras"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    h.clock.0.fetch_add(idle, Ordering::SeqCst);
    // The use above advanced last_seen (in memory and through the store), one idle period later it ends.
    let resp = to(
        &app,
        with_session(req(Method::GET, "/api/v1/cameras"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_session_cookie_in_the_wrong_shape_is_401_without_a_clearing_header() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    let two = req(Method::GET, "/api/v1/cameras")
        .h("cookie", format!("{COOKIE_NAME}={}", alice.cookie_value))
        .h("cookie", format!("{COOKIE_NAME}={}", alice.cookie_value));
    let resp = to(&app, two).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
    let junk = req(Method::GET, "/api/v1/cameras").h("cookie", format!("{COOKIE_NAME}=short"));
    let resp = to(&app, junk).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
}

#[tokio::test]
async fn an_authorization_header_is_the_only_credential_even_beside_a_good_cookie() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    // No fallback to the cookie: a bad bearer is 401 although the cookie is good.
    let r = with_session(req(Method::GET, "/api/v1/cameras"), &alice).h(
        "authorization",
        "Bearer wl_aaaaaaaa_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    );
    let resp = to(&app, r).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
}

// ---- Origin spellings (#428) -------------------------------------------------------------------------

#[tokio::test]
async fn a_v4_mapped_ipv6_origin_matches_in_both_spellings() {
    // The configured entry is written in the hex form browsers send; the header in either form
    // must normalise the same way through the core parser.
    for configured in ["https://[::ffff:7f00:1]", "https://[::ffff:127.0.0.1]"] {
        let mut cfg = config(true, true, Environment::Production);
        cfg.allowed_origins = vec![AllowedOrigin::parse_header(configured).unwrap()];
        let fake = Fake::default();
        let h = harness_with(fake.clone(), cfg);
        let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
        fake.add_user(1, "alice", &hash, Role::Viewer);
        let app = full_app(&h, ROUTES);
        // Log in with a spelling that is allowed (the login route uses the same set).
        let resp = send(
            &h,
            req(Method::POST, "/api/v1/session")
                .h("origin", "https://[::ffff:7f00:1]")
                .json(&format!(r#"{{"username":"alice","password":"{PW}"}}"#)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{configured}");
        let cookie = set_cookies(&resp).remove(0);
        let value = cookie
            .split(';')
            .next()
            .unwrap()
            .split_once('=')
            .unwrap()
            .1
            .to_owned();
        let l = Login {
            cookie_value: value,
            csrf: json_of(resp).await["csrf_token"]
                .as_str()
                .unwrap()
                .to_owned(),
        };
        for origin in [
            "https://[::ffff:7f00:1]",
            "https://[::ffff:127.0.0.1]",
            "https://[::FFFF:7F00:1]",
            "https://[0:0:0:0:0:ffff:7f00:1]",
            "https://[::ffff:7f00:1]:443",
        ] {
            let r = with_session(req(Method::GET, "/api/v1/cameras"), &l).h("origin", origin);
            assert_eq!(
                to(&app, r).await.status(),
                StatusCode::OK,
                "{configured} vs {origin}"
            );
        }
        for origin in [
            "https://[::ffff:7f00:2]",
            "https://[::ffff:7f00:1]:8443",
            "https://127.0.0.1",
        ] {
            let r = with_session(req(Method::GET, "/api/v1/cameras"), &l).h("origin", origin);
            assert_eq!(
                to(&app, r).await.status(),
                StatusCode::FORBIDDEN,
                "{configured} vs {origin}"
            );
        }
    }
}

// ---- logging ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_cookie_the_session_id_and_the_csrf_token_never_appear_in_trace_output() {
    capture();
    let h = harness();
    let app = full_app(&h, ROUTES);
    // The login response carries `Set-Cookie`; later requests carry `Cookie` and the CSRF header.
    let mut login = login_req("alice", PW)
        .h("x-control", "visible-marker-293")
        .build();
    login
        .extensions_mut()
        .insert(ConnectInfo("192.0.2.10:1".parse::<SocketAddr>().unwrap()));
    let resp = app.clone().oneshot(login).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = set_cookies(&resp).remove(0);
    let id = cookie
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let csrf = json_of(resp).await["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let l = Login {
        cookie_value: id.clone(),
        csrf: csrf.clone(),
    };
    let ok = full_headers(req(Method::PUT, PUT_PREFS), &l)
        .json("{}")
        .h("x-control", "visible-marker-293");
    assert_eq!(to(&app, ok).await.status(), StatusCode::OK);
    let refused = with_session(req(Method::GET, "/api/v1/cameras"), &l)
        .h("origin", "https://evil.example")
        .h("x-control", "visible-marker-293");
    assert_eq!(to(&app, refused).await.status(), StatusCode::FORBIDDEN);
    let out = captured();
    // Positive control: headers are traced, so the absences are meaningful.
    assert!(out.contains("visible-marker-293"), "headers not traced");
    assert!(
        out.contains("x-wardenlens-csrf") || out.contains("cookie"),
        "sensitive names are traced as redacted"
    );
    for secret in [&id, &csrf, &cookie] {
        assert!(
            !out.contains(secret.as_str()),
            "a session secret leaked into trace output"
        );
    }
}

// ---- bearer callers ------------------------------------------------------------------------------------

use std::collections::HashMap;

use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};

use crate::access::Csrf;
use crate::token::Token;

#[derive(Default)]
struct Tokens(Mutex<HashMap<String, TokenRecord>>);

impl Tokens {
    fn mint(&self, role: Role, revoked: bool) -> String {
        let t = Token::generate().unwrap();
        self.0.lock().unwrap().insert(
            t.id().as_str().to_owned(),
            TokenRecord {
                digest: t.secret().digest(),
                revoked,
                role,
            },
        );
        format!("Bearer {}", t.expose())
    }
}

impl TokenStore for Tokens {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl std::future::Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send
    {
        std::future::ready(Ok(self.0.lock().unwrap().get(id.as_str()).cloned()))
    }
}

fn app_with_tokens(h: &Harness, tokens: Arc<Tokens>, table: &'static [Row]) -> Router {
    crate::tests::router_with_store(
        tokens,
        crate::Extra {
            limits: crate::LIMITS,
            ui: None,
            sessions: Some(routes_shared(h.svc.clone())),
            table,
        },
    )
}

/// The real table plus a state-changing row the router has no handler for: a request that passes
/// the layer reaches axum and gets its `405`, a refusal is the layer's own `403`.
fn table_with_post_cameras() -> &'static [Row] {
    let mut rows = ROUTES.to_vec();
    rows.push(Row {
        method: Method::POST,
        path: "/api/v1/cameras",
        access: Access::Viewer,
        csrf: Csrf::Always,
        head: Head::Inherit,
        touches: true,
        while_must_change: crate::access::WhileMustChange::Closed,
        fresh: false,
    });
    leak(rows)
}

#[tokio::test]
async fn a_bearer_post_needs_no_csrf_header_and_a_cookie_post_does() {
    let h = harness();
    let tokens = Arc::new(Tokens::default());
    let viewer = tokens.mint(Role::Viewer, false);
    let app = app_with_tokens(&h, tokens, table_with_post_cameras());
    let alice = log_in(&h, "alice").await;
    // Passed the layer, so axum (which has no POST handler) answers 405.
    for r in [
        req(Method::POST, "/api/v1/cameras").h("authorization", viewer.clone()),
        req(Method::POST, "/api/v1/cameras")
            .h("authorization", viewer.clone())
            .h("origin", ORIGIN_OK),
        // Sec-Fetch-Site is a browser signal: only a cookie caller is judged by it.
        req(Method::POST, "/api/v1/cameras")
            .h("authorization", viewer.clone())
            .h("sec-fetch-site", "cross-site"),
    ] {
        assert_eq!(to(&app, r).await.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
    let cookie_post =
        with_session(req(Method::POST, "/api/v1/cameras"), &alice).h("origin", ORIGIN_OK);
    let (status, body) = error_of(to(&app, cookie_post).await).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"csrf_failed"}"#)
    );
}

#[tokio::test]
async fn a_bearer_origin_is_checked_when_present() {
    let h = harness();
    let tokens = Arc::new(Tokens::default());
    let viewer = tokens.mint(Role::Viewer, false);
    let app = app_with_tokens(&h, tokens, ROUTES);
    let get = || req(Method::GET, "/api/v1/cameras").h("authorization", viewer.clone());
    assert_eq!(to(&app, get()).await.status(), StatusCode::OK);
    assert_eq!(
        to(&app, get().h("origin", ORIGIN_OK)).await.status(),
        StatusCode::OK
    );
    for origin in ["https://evil.example", "null"] {
        let (status, body) = error_of(to(&app, get().h("origin", origin)).await).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(body, r#"{"error":"origin_not_allowed"}"#);
    }
    let two = get().h("origin", ORIGIN_OK).h("origin", ORIGIN_OK);
    assert_eq!(to(&app, two).await.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_token_has_its_own_role() {
    let rows: Vec<Row> = ROUTES
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if r.path == "/api/v1/storage" {
                r.access = Access::Admin;
            }
            r
        })
        .collect();
    let h = harness();
    let tokens = Arc::new(Tokens::default());
    let viewer = tokens.mint(Role::Viewer, false);
    let admin = tokens.mint(Role::Admin, false);
    let app = app_with_tokens(&h, tokens, leak(rows));
    let (status, body) = error_of(
        to(
            &app,
            req(Method::GET, "/api/v1/storage").h("authorization", viewer.clone()),
        )
        .await,
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"forbidden"}"#)
    );
    let resp = to(
        &app,
        req(Method::GET, "/api/v1/storage").h("authorization", admin),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // A viewer token still reads a viewer row.
    let resp = to(
        &app,
        req(Method::GET, "/api/v1/cameras").h("authorization", viewer),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_token_is_403_on_a_session_only_row_and_401_when_it_is_not_a_token() {
    let h = harness();
    let tokens = Arc::new(Tokens::default());
    let admin = tokens.mint(Role::Admin, false);
    let revoked = tokens.mint(Role::Admin, true);
    let app = app_with_tokens(&h, tokens, ROUTES);
    for r in ROUTES.iter().filter(|r| r.access == Access::SessionViewer) {
        let call = |auth: &str| full_headers_bearer(req(r.method.clone(), concrete(r.path)), auth);
        let (status, body) = error_of(to(&app, call(&admin)).await).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{} {}", r.method, r.path);
        assert_eq!(body, r#"{"error":"forbidden"}"#);
        let resp = to(&app, call(&revoked)).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{} {}",
            r.method,
            r.path
        );
        assert_eq!(resp.headers()["www-authenticate"], "Bearer");
    }
}

fn full_headers_bearer(r: Req, auth: &str) -> Req {
    r.h("authorization", auth.to_owned()).h("origin", ORIGIN_OK)
}

#[tokio::test]
async fn a_public_row_ignores_a_bad_bearer_and_a_bad_cookie() {
    let h = harness();
    let app = app_with_tokens(&h, Arc::new(Tokens::default()), ROUTES);
    let r = req(Method::GET, "/api/v1/health")
        .h("authorization", "Bearer nonsense")
        .h("cookie", format!("{COOKIE_NAME}=nonsense"));
    let resp = to(&app, r).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(set_cookies(&resp), Vec::<String>::new());
}

#[tokio::test]
async fn a_bearer_unknown_path_is_404_after_authentication() {
    let h = harness();
    let tokens = Arc::new(Tokens::default());
    let viewer = tokens.mint(Role::Viewer, false);
    let app = app_with_tokens(&h, tokens, ROUTES);
    let (status, body) = error_of(
        to(
            &app,
            req(Method::GET, "/api/v1/no-such").h("authorization", viewer),
        )
        .await,
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#)
    );
}

#[tokio::test]
async fn an_unsafe_method_needs_origin_and_csrf_even_on_a_row_that_says_never() {
    // The row is the only source of the media set, but the method alone makes a request unsafe: a
    // row mistakenly written `Never` must not open an unprotected state change to a cookie.
    let mut rows = ROUTES.to_vec();
    rows.push(Row {
        method: Method::POST,
        path: "/api/v1/cameras",
        access: Access::Viewer,
        csrf: Csrf::Never,
        head: Head::Inherit,
        touches: true,
        while_must_change: crate::access::WhileMustChange::Closed,
        fresh: false,
    });
    let h = harness();
    let app = full_app(&h, leak(rows));
    let alice = log_in(&h, "alice").await;
    let post = || with_session(req(Method::POST, "/api/v1/cameras"), &alice);
    let (status, body) = error_of(to(&app, post()).await).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"origin_not_allowed"}"#)
    );
    let (status, body) = error_of(to(&app, post().h("origin", ORIGIN_OK)).await).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"csrf_failed"}"#)
    );
    // Both given: through the layer, to axum's 405 (there is no POST handler).
    let both = post()
        .h("origin", ORIGIN_OK)
        .h("x-wardenlens-csrf", alice.csrf.clone());
    assert_eq!(
        to(&app, both).await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn a_websocket_style_row_requires_origin_from_a_cookie_but_no_csrf_header() {
    // The storage route stands in for an upgrade route: its row is relabelled `OriginOnly`.
    let rows: Vec<Row> = ROUTES
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if r.path == "/api/v1/storage" {
                r.csrf = Csrf::OriginOnly;
            }
            r
        })
        .collect();
    let h = harness();
    let app = full_app(&h, leak(rows));
    let alice = log_in(&h, "alice").await;
    let upgrade = || with_session(req(Method::GET, "/api/v1/storage"), &alice);
    let (status, body) = error_of(to(&app, upgrade()).await).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"origin_not_allowed"}"#)
    );
    let (status, _) = error_of(to(&app, upgrade().h("origin", "https://evil.example")).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Origin allowed and no CSRF header: through the layer to the handler.
    let resp = to(&app, upgrade().h("origin", ORIGIN_OK)).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

// ---- the row follows the router's match (round 2) ---------------------------------------------------

#[tokio::test]
async fn a_static_route_beside_an_id_route_without_a_row_is_403_for_a_viewer() {
    // The router prefers `/cameras/discover` to `/cameras/{id}`; the table has a row only for the
    // second. The row must follow the router's choice, not the first pattern that fits.
    async fn ok() -> &'static str {
        "ok"
    }
    let h = harness();
    let (_, auth) = crate::sessions::routes_parts(h.svc.clone());
    let router = Router::new()
        .route("/api/v1/cameras/{id}", axum::routing::get(ok))
        .route("/api/v1/cameras/discover", axum::routing::get(ok));
    let app = crate::auth::layer_for_tests(router, auth);
    let alice = log_in(&h, "alice").await;
    let (status, body) = error_of(
        to(
            &app,
            with_session(req(Method::GET, "/api/v1/cameras/discover"), &alice),
        )
        .await,
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::FORBIDDEN, r#"{"error":"forbidden"}"#)
    );
    // The listed pattern still works, and an unmatched path is 404 after authentication.
    let resp = to(
        &app,
        with_session(req(Method::GET, "/api/v1/cameras/x"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = to(
        &app,
        with_session(req(Method::GET, "/api/v1/cameras/x/y"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn every_get_row_has_a_head_verdict_and_every_path_refuses_an_unlisted_method() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    for r in ROUTES.iter().filter(|r| r.method == Method::GET) {
        let uri = concrete(r.path);
        if r.access != Access::Public {
            let resp = to(&app, req(Method::HEAD, uri)).await;
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "HEAD {uri} unauthenticated"
            );
            assert!(resp.headers().get(ALLOW).is_none(), "HEAD {uri}");
        }
        // With the GET row's own proof, HEAD is not refused by the layer.
        let resp = to(&app, full_headers(req(Method::HEAD, uri), &alice)).await;
        let get = to(&app, full_headers(req(Method::GET, uri), &alice)).await;
        let refused = |s: StatusCode| s == StatusCode::UNAUTHORIZED || s == StatusCode::FORBIDDEN;
        assert_eq!(refused(resp.status()), refused(get.status()), "HEAD {uri}");
    }
    let paths: BTreeSet<&str> = ROUTES.iter().map(|r| r.path).collect();
    for path in paths {
        let uri = concrete(path);
        let public = ROUTES
            .iter()
            .filter(|r| r.path == path)
            .all(|r| r.access == Access::Public);
        let unlisted = Method::from_bytes(b"PROPFIND").unwrap();
        let resp = to(&app, req(unlisted.clone(), uri)).await;
        if public {
            assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{uri}");
            continue;
        }
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        assert!(
            resp.headers().get(ALLOW).is_none(),
            "{uri} 401 must not name methods"
        );
        let resp = to(&app, with_session(req(unlisted, uri), &alice)).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{uri}");
        assert_eq!(resp.headers().get_all(ALLOW).iter().count(), 1, "{uri}");
        // The value is the path's rows in table order, HEAD after an inheriting GET.
        let mut methods: Vec<&str> = Vec::new();
        for r in ROUTES.iter().filter(|r| r.path == path) {
            methods.push(r.method.as_str());
            if r.method == Method::GET && r.head == Head::Inherit {
                methods.push("HEAD");
            }
        }
        assert_eq!(resp.headers()[ALLOW], methods.join(", ").as_str(), "{uri}");
    }
}

#[tokio::test]
async fn a_router_without_sessions_answers_the_session_paths_with_401_like_any_unknown_path() {
    let app = crate::tests::router_with_extra(crate::Extra {
        limits: crate::LIMITS,
        ui: None,
        sessions: None,
        table: ROUTES,
    });
    for (m, uri) in [
        (Method::POST, "/api/v1/session"),
        (Method::GET, "/api/v1/session"),
        (Method::POST, "/api/v1/no-such"),
    ] {
        let (status, body) = error_of(to(&app, req(m, uri).h("origin", ORIGIN_OK)).await).await;
        assert_eq!(
            (status, body.as_str()),
            (StatusCode::UNAUTHORIZED, r#"{"error":"unauthorized"}"#)
        );
    }
}

#[tokio::test]
async fn a_logout_does_not_write_last_seen_but_other_cookie_requests_do() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let alice = log_in(&h, "alice").await;
    h.clock.0.fetch_add(120_000, Ordering::SeqCst);
    let flushes = || h.fake.with(|d| d.flushes);
    let before = flushes();
    let resp = to(
        &app,
        with_session(req(Method::GET, "/api/v1/cameras"), &alice),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(flushes(), before + 1);
    h.clock.0.fetch_add(120_000, Ordering::SeqCst);
    let logout = full_headers(req(Method::DELETE, "/api/v1/session"), &alice);
    assert_eq!(to(&app, logout).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        flushes(),
        before + 1,
        "the logout wrote last_seen of a row it deletes"
    );
}

#[tokio::test]
async fn the_set_cookie_of_a_login_is_marked_sensitive_on_the_response() {
    let h = harness();
    let app = full_app(&h, ROUTES);
    let mut login = login_req("alice", PW).build();
    login
        .extensions_mut()
        .insert(ConnectInfo("192.0.2.10:1".parse::<SocketAddr>().unwrap()));
    let resp = app.oneshot(login).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cookies: Vec<_> = resp.headers().get_all(SET_COOKIE).iter().collect();
    assert_eq!(cookies.len(), 1);
    assert!(
        cookies[0].is_sensitive(),
        "Set-Cookie must be marked sensitive"
    );
}

/// The trace layer sees the response as it passes outward, so `Set-Cookie` must be marked by a layer
/// inside it. The test-only response event logs the header summary the trace layer is given.
#[tokio::test]
async fn the_trace_layer_sees_set_cookie_already_marked_sensitive() {
    capture();
    let h = harness();
    let app = full_app(&h, ROUTES);
    let mut login = login_req("alice", PW).build();
    login
        .extensions_mut()
        .insert(ConnectInfo("192.0.2.10:1".parse::<SocketAddr>().unwrap()));
    let resp = app.oneshot(login).await.unwrap();
    let cookie = set_cookies(&resp).remove(0);
    let id = cookie
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let out = captured();
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("response set-cookie (test only)"))
        .collect();
    assert!(
        !lines.is_empty(),
        "no response header line carried set-cookie"
    );
    for l in &lines {
        assert!(
            l.contains("sensitive=true"),
            "the trace layer saw an unmarked Set-Cookie: {l}"
        );
        assert!(
            !l.contains(&id),
            "the session id reached a response line: {l}"
        );
    }
    assert!(!out.contains(&id));
}
