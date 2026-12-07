//! Adversary round 1 for #297: the session state, the guard, the return route, the CSRF rule across the session
//! lifecycle and secret redaction. Public API only.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a failing helper must fail the test loudly"
)]

use std::cell::RefCell;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Client, MAX_BODY, Request, Response, Transport, TransportError,
};
use wardenlens_ui::api::ops::{GET_SESSION, LOGIN, LOGOUT, OPS, OpKind};
use wardenlens_ui::api::types::{Bootstrap, LoginRequest, Secret};
use wardenlens_ui::routes::{Route, resolve};
use wardenlens_ui::session::{
    DEFAULT_RETURN, LoginFailure, LogoutOutcome, SessionState, guard, login_path_for, return_route,
};

const TOKEN: &str = "csrf-TOKEN-0123456789abcdefghijklmnopqrstuvw";
const PASSWORD: &str = "hunter2-PASSWORD-zz";

fn boot_json(token: &str, env: &str) -> String {
    format!(
        r#"{{"user":{{"name":"ann","role":"viewer"}},"csrf_token":"{token}","environment":"{env}","idle_expires_at_ms":1,"absolute_expires_at_ms":2,"ui_bundle":null}}"#
    )
}

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

struct Fake {
    seen: RefCell<Vec<Request>>,
    status: u16,
    body: Vec<u8>,
}

impl Fake {
    fn new(status: u16, body: &str) -> Self {
        Self {
            seen: RefCell::new(Vec::new()),
            status,
            body: body.as_bytes().to_vec(),
        }
    }
}

impl Transport for &Fake {
    fn send(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>> {
        self.seen.borrow_mut().push(req);
        std::future::ready(Ok(Response {
            status: self.status,
            body: self.body.clone(),
            retry_after: None,
        }))
    }
}

/// Minimal percent-decoder, as the router applies to the `next` query value.
fn decode(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).expect("ascii");
            out.push(u8::from_str_radix(hex, 16).expect("hex"));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).expect("utf-8")
}

fn split(target: &str) -> (String, Option<String>) {
    match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.strip_prefix("next=").map(decode)),
        None => (target.to_owned(), None),
    }
}

fn active() -> SessionState {
    let body: Bootstrap = serde_json::from_str(&boot_json(TOKEN, "production")).expect("bootstrap");
    SessionState::from_bootstrap(Ok(body))
}

// ---------- the return-route validator ----------

#[test]
fn the_return_route_refuses_a_hostile_table() {
    let long = format!("/live/{}", "a".repeat(65));
    for bad in [
        "/\t/evil.example",
        "/\\/evil.example",
        "\\\\evil.example",
        "/%2f%2fevil.example",
        "/%2F/evil",
        "/live/%2F%2Fevil",
        "/live/a%00",
        "/live/a\0",
        "/live/\u{202e}a",
        "/live/\u{0301}",
        "/live/\u{ff0e}\u{ff0e}",
        "/l\u{0131}ve",
        "/LIVE",
        "/Live",
        "/live/ a",
        "/live/a b",
        "/live\r\n/x",
        "/live/a/",
        "/live//a",
        "/live/.",
        "/live/..",
        "/live/a/..",
        "/live/../..//evil",
        "/./live",
        "/../live",
        "live",
        "./live",
        "?next=/live",
        "#/live",
        "/live@evil.example",
        "data:text/html,x",
        "vbscript:x",
        "JaVaScRiPt:alert(1)",
        "\u{0}",
        "/login?next=//evil",
        "/login",
        "/LOGIN",
        "/login/",
        long.as_str(),
    ] {
        assert_eq!(return_route(Some(bad)), DEFAULT_RETURN, "{bad:?}");
    }
}

#[test]
fn every_accepted_return_route_is_a_same_origin_absolute_path() {
    // A route the guard navigates to must never be scheme-relative, carry a scheme, a backslash or a control.
    let samples = [
        "/",
        "/live",
        "/cameras/javascript:alert(1)",
        "/archive/a:b/c+d",
        "/cameras/...",
        "/cameras/~",
        "/settings/a.b/c_d",
    ];
    for s in samples {
        let r = return_route(Some(s));
        assert!(r.starts_with('/'), "{s:?} -> {r:?}");
        assert!(!r.starts_with("//"), "{s:?} -> {r:?}");
        assert!(
            !r.contains('\\') && !r.chars().any(char::is_control),
            "{s:?}"
        );
        assert!(matches!(resolve(&r), Route::Section(_)), "{s:?}");
    }
}

// ---------- the guard ----------

#[test]
fn the_guard_settles_within_two_steps_from_any_state_path_and_next() {
    let paths = [
        "/",
        "/live",
        "/login",
        "/login/",
        "/login/x",
        "/nope",
        "/live/a/b",
        "/live/a/b/c",
        "//x",
        "/cameras/c+1:2",
        "/archive/2026-11-29T10:00:00+02:00/x",
        "",
        "login",
        "/Login",
    ];
    let nexts = [
        None,
        Some("/"),
        Some("/live"),
        Some("/login"),
        Some("/login?next=/login"),
        Some("//evil"),
        Some("/cameras/c+1:2"),
        Some(""),
    ];
    let states = [
        SessionState::Loading,
        SessionState::Anonymous,
        active(),
        SessionState::Unavailable,
        SessionState::Failed,
    ];
    for state in &states {
        for path in paths {
            for next in nexts {
                let mut p = path.to_owned();
                let mut n = next.map(str::to_owned);
                let mut steps = 0;
                while let Some(target) = guard(state, &p, n.as_deref()) {
                    steps += 1;
                    assert!(steps <= 1, "{state:?} {path:?} {next:?}: loops at {target}");
                    let (tp, tn) = split(&target);
                    // The target is a page the app renders, never a not-found or off-site path.
                    assert!(tp.starts_with('/') && !tp.starts_with("//"), "{target}");
                    assert_ne!(resolve(&tp), Route::NotFound, "{target}");
                    p = tp;
                    n = tn;
                }
            }
        }
    }
}

#[test]
fn an_anonymous_user_returns_to_exactly_the_route_they_asked_for() {
    for path in [
        "/",
        "/live",
        "/cameras/reolink-1",
        "/archive/cam-1/2026-11-29T10:00:00+02:00",
        "/archive/a~b/c_d.e",
        "/settings/x:y",
    ] {
        let to_login = guard(&SessionState::Anonymous, path, None).expect("redirects");
        let (lp, next) = split(&to_login);
        assert_eq!(resolve(&lp), Route::Login, "{to_login}");
        let back = guard(&active(), &lp, next.as_deref()).expect("returns");
        assert_eq!(back, path);
    }
}

// ---------- the bootstrap outcome over every status ----------

#[test]
fn the_bootstrap_maps_every_status_through_the_real_client() {
    let good = boot_json(TOKEN, "staging");
    for status in 100u16..=599 {
        let fake = Fake::new(status, &good);
        let result = block_on(Client::new(&fake).get::<Bootstrap>(&GET_SESSION, &[], &[]));
        let state = SessionState::from_bootstrap(result);
        let want = match status {
            200..=299 => "active",
            401 => "anonymous",
            503 => "unavailable",
            _ => "failed",
        };
        assert_eq!(state.name(), want, "status {status}");
        // No status other than a 2xx ever yields a token.
        assert_eq!(
            state.csrf_token().is_some(),
            want == "active",
            "status {status}"
        );
    }
}

#[test]
fn a_malformed_or_oversized_bootstrap_is_failed_never_active() {
    for body in [
        String::new(),
        "null".to_owned(),
        "{}".to_owned(),
        r#"{"user":null}"#.to_owned(),
        boot_json(TOKEN, "staging").replace("\"csrf_token\"", "\"csrf\""),
        boot_json(TOKEN, "staging").replace("\"ann\"", "1"),
        "x".repeat(MAX_BODY + 1),
    ] {
        let fake = Fake::new(200, &body);
        let state =
            SessionState::from_bootstrap(block_on(Client::new(&fake).get(&GET_SESSION, &[], &[])));
        assert_eq!(
            state,
            SessionState::Failed,
            "{}",
            &body[..body.len().min(60)]
        );
    }
    // A 204 to the bootstrap has no body to read: failed, not active.
    let fake = Fake::new(204, "");
    let state =
        SessionState::from_bootstrap(block_on(Client::new(&fake).get(&GET_SESSION, &[], &[])));
    assert_eq!(state, SessionState::Failed);
}

#[test]
fn login_and_logout_outcomes_for_every_status() {
    for status in 100u16..=599 {
        let fake = Fake::new(status, &boot_json(TOKEN, "production"));
        let body = LoginRequest {
            username: "ann".into(),
            password: Secret::new(PASSWORD.into()),
        };
        let r = block_on(Client::new(&fake).call::<Bootstrap, _>(&LOGIN, &[], &[], Some(&body)));
        match status {
            200..=299 => assert!(r.is_ok(), "{status}"),
            401 | 403 => assert_eq!(
                LoginFailure::from_error(&r.expect_err("err")),
                LoginFailure::Refused
            ),
            429 => assert_eq!(
                LoginFailure::from_error(&r.expect_err("err")),
                LoginFailure::Throttled
            ),
            503 => assert_eq!(
                LoginFailure::from_error(&r.expect_err("err")),
                LoginFailure::Unavailable
            ),
            _ => assert_eq!(
                LoginFailure::from_error(&r.expect_err("err")),
                LoginFailure::Other,
                "{status}"
            ),
        }

        let fake = Fake::new(status, "");
        let r = block_on(Client::new(&fake).with_csrf(TOKEN.into()).call::<(), ()>(
            &LOGOUT,
            &[],
            &[],
            None,
        ));
        let want = if (200..=299).contains(&status) || status == 401 {
            LogoutOutcome::SignedOut
        } else {
            LogoutOutcome::Failed
        };
        assert_eq!(LogoutOutcome::from_result(&r), want, "{status}");
    }
}

// ---------- the CSRF rule across the session lifecycle ----------

fn csrf_headers(req: &Request) -> Vec<String> {
    req.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(CSRF_HEADER))
        .map(|(_, v)| v.clone())
        .collect()
}

fn call_every_op(client: &Client<&Fake>) {
    for op in OPS {
        if !matches!(op.kind, OpKind::Http(_)) {
            continue;
        }
        let params: Vec<(&str, &str)> = op.path_params.iter().map(|n| (*n, "x1")).collect();
        let query: Vec<(&str, &str)> = op
            .query
            .iter()
            .filter(|q| q.required)
            .map(|q| (q.name, "1"))
            .collect();
        let _ = block_on(client.call::<serde_json::Value, ()>(op, &params, &query, None));
    }
}

#[test]
fn the_csrf_header_follows_the_session_through_login_and_logout() {
    // Before login: the bootstrap and the login carry no header.
    let fake = Fake::new(401, "");
    let state = SessionState::from_bootstrap(block_on(Client::new(&fake).get::<Bootstrap>(
        &GET_SESSION,
        &[],
        &[],
    )));
    assert_eq!(state, SessionState::Anonymous);
    assert_eq!(state.csrf_token(), None);
    let client = match state.csrf_token() {
        Some(t) => Client::new(&fake).with_csrf(t),
        None => Client::new(&fake),
    };
    call_every_op(&client);
    for req in fake.seen.borrow().iter() {
        assert!(csrf_headers(req).is_empty(), "{} before login", req.url);
    }

    // Login.
    let fake = Fake::new(200, &boot_json(TOKEN, "production"));
    let body = LoginRequest {
        username: "ann".into(),
        password: Secret::new(PASSWORD.into()),
    };
    let boot = block_on(Client::new(&fake).call::<Bootstrap, _>(&LOGIN, &[], &[], Some(&body)))
        .expect("login");
    assert_eq!(csrf_headers(&fake.seen.borrow()[0]), Vec::<String>::new());
    let state = SessionState::from_bootstrap(Ok(boot));

    // Signed in: every op carries exactly the session's token.
    let fake = Fake::new(200, "null");
    let client = Client::new(&fake).with_csrf(state.csrf_token().expect("token"));
    call_every_op(&client);
    let seen = fake.seen.borrow();
    assert!(seen.len() >= OPS.len() - 1);
    for req in seen.iter() {
        assert_eq!(csrf_headers(req), [TOKEN.to_owned()], "{}", req.url);
    }
    drop(seen);

    // Logout (204): the token is gone.
    let fake = Fake::new(204, "");
    let r = block_on(
        Client::new(&fake)
            .with_csrf(state.csrf_token().expect("token"))
            .call::<(), ()>(&LOGOUT, &[], &[], None),
    );
    assert_eq!(csrf_headers(&fake.seen.borrow()[0]), [TOKEN.to_owned()]);
    let state = match LogoutOutcome::from_result(&r) {
        LogoutOutcome::SignedOut => SessionState::Anonymous,
        LogoutOutcome::Failed => state,
    };
    assert_eq!(state.csrf_token(), None);

    // A 401 from any call clears it as well.
    assert_eq!(
        active()
            .after_error(&ApiError::Unauthenticated)
            .csrf_token(),
        None
    );
}

#[test]
fn a_second_login_replaces_the_token() {
    let first = active();
    let body: Bootstrap = serde_json::from_str(&boot_json("other-token", "staging")).expect("boot");
    let second = SessionState::from_bootstrap(Ok(body));
    assert_ne!(first.csrf_token(), second.csrf_token());
    assert_eq!(second.csrf_token().as_deref(), Some("other-token"));
}

// ---------- redaction ----------

#[test]
fn no_debug_or_display_of_a_session_value_shows_a_secret() {
    let boot: Bootstrap = serde_json::from_str(&boot_json(TOKEN, "staging")).expect("boot");
    let login = LoginRequest {
        username: "ann".into(),
        password: Secret::new(PASSWORD.into()),
    };
    let state = SessionState::from_bootstrap(Ok(boot.clone()));
    let client = Client::new(Null).with_csrf(TOKEN.into());
    for shown in [
        format!("{boot:?}"),
        format!("{boot:#?}"),
        format!("{login:?}"),
        format!("{login:#?}"),
        format!("{state:?}"),
        format!("{state:#?}"),
        format!("{:?}", Secret::new(TOKEN.into())),
        format!("{client:?}"),
        format!("{:?}", ApiError::Unauthenticated),
        format!("{}", ApiError::Unauthenticated),
    ] {
        assert!(
            !shown.contains(TOKEN) && !shown.contains(PASSWORD),
            "{shown}"
        );
    }
}

struct Null;

impl Transport for Null {
    fn send(&self, _req: Request) -> impl Future<Output = Result<Response, TransportError>> {
        std::future::ready(Err(TransportError::Network))
    }
}

#[test]
#[ignore = "#479: fails until the follow-up fix lands"]
fn the_request_handed_to_the_transport_does_not_print_the_csrf_token_or_password() {
    // `Request` is public and derives `Debug`; a transport (or a future log line) that prints it must not leak the
    // session credential, the same promise `Client`'s and `Secret`'s `Debug` make.
    let fake = Fake::new(200, &boot_json(TOKEN, "production"));
    let body = LoginRequest {
        username: "ann".into(),
        password: Secret::new(PASSWORD.into()),
    };
    let _ = block_on(
        Client::new(&fake)
            .with_csrf(TOKEN.into())
            .call::<Bootstrap, _>(&LOGIN, &[], &[], Some(&body)),
    );
    let req = fake.seen.borrow()[0].clone();
    let shown = format!("{req:?}");
    assert!(!shown.contains(TOKEN), "token in Request Debug: {shown}");
    let pw_bytes = format!("{:?}", PASSWORD.as_bytes());
    let pw_bytes = pw_bytes.trim_start_matches('[').trim_end_matches(']');
    assert!(
        !shown.contains(pw_bytes),
        "password bytes in Request Debug: {shown}"
    );
}

#[test]
fn secrets_round_trip_through_serde_unchanged() {
    for v in [
        "",
        "a",
        "with \"quote\" and \\",
        "\u{0}\u{1f600}\u{202e}",
        &"x".repeat(10_000),
    ] {
        let json = serde_json::to_string(&Secret::new(v.to_owned())).expect("ser");
        let back: Secret = serde_json::from_str(&json).expect("de");
        assert_eq!(back.expose(), v);
    }
    let login = LoginRequest {
        username: "ann".into(),
        password: Secret::new(PASSWORD.into()),
    };
    let json = serde_json::to_string(&login).expect("ser");
    assert_eq!(
        json,
        format!(r#"{{"username":"ann","password":"{PASSWORD}"}}"#)
    );
    let back: LoginRequest = serde_json::from_str(&json).expect("de");
    assert_eq!(back, login);
}

#[test]
fn the_remembered_route_survives_login_path_encoding() {
    for p in ["/", "/live", "/cameras/a+b", "/archive/x:y/~z"] {
        let l = login_path_for(p);
        assert!(l.starts_with("/login?next="), "{l}");
        assert!(
            !l[12..].contains('/') && !l[12..].contains('+') && !l[12..].contains('&'),
            "{l}"
        );
    }
}
