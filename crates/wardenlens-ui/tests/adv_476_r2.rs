//! Adversary round 2 for #476: `Retry-After` and `csrf_failed` recovery of the UI API client, driven through a scripted
//! transport and a counting sleeper. Every test counts requests and sleeps exactly. Public API only.

#![cfg(not(target_arch = "wasm32"))]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Request, Response, Transport, TransportError, parse_error_code,
};
use wardenlens_ui::api::ops::{GET_CAMERA, GET_SESSION, LIST_CAMERAS, LOGOUT, Method};
use wardenlens_ui::api::resilience::{Sleeper, call_with_csrf_refresh, fetch_bootstrap};
use wardenlens_ui::api::spec::path;
use wardenlens_ui::api::types::{Bootstrap, CameraList};
use wardenlens_ui::session::{Environment, LogoutOutcome, SessionState};

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

struct Script {
    replies: RefCell<VecDeque<Result<Response, TransportError>>>,
    seen: RefCell<Vec<Request>>,
}

impl Script {
    fn new(replies: Vec<Result<Response, TransportError>>) -> Self {
        Self {
            replies: RefCell::new(replies.into()),
            seen: RefCell::new(Vec::new()),
        }
    }
    fn count(&self) -> usize {
        self.seen.borrow().len()
    }
    fn csrf_of(&self, n: usize) -> Option<String> {
        self.seen
            .borrow()
            .get(n)?
            .headers
            .iter()
            .find(|(k, _)| *k == CSRF_HEADER)
            .map(|(_, v)| v.clone())
    }
}

impl Transport for &Script {
    fn send(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>> {
        self.seen.borrow_mut().push(req);
        let next = self
            .replies
            .borrow_mut()
            .pop_front()
            .unwrap_or(Err(TransportError::Network));
        std::future::ready(next)
    }
}

#[derive(Default)]
struct Waits(RefCell<Vec<u32>>);

impl Sleeper for &Waits {
    fn sleep(&self, secs: u32) -> impl Future<Output = ()> {
        self.0.borrow_mut().push(secs);
        std::future::ready(())
    }
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the script holds transport results"
)]
fn reply(status: u16, body: &str, retry_after: Option<&str>) -> Result<Response, TransportError> {
    Ok(Response {
        status,
        body: body.as_bytes().to_vec(),
        retry_after: retry_after.map(str::to_owned),
    })
}

fn boot_body(user: &str, role: &str, token: &str, env: &str) -> String {
    format!(
        r#"{{"user":{{"name":"{user}","role":"{role}"}},"csrf_token":"{token}","environment":"{env}","idle_expires_at_ms":1,"absolute_expires_at_ms":2}}"#
    )
}

fn boot(token: &str) -> Result<Response, TransportError> {
    reply(200, &boot_body("ann", "viewer", token, "production"), None)
}

const STANDIN: &str = r#"{"error":"unavailable"}"#;
const CSRF: &str = r#"{"error":"csrf_failed"}"#;
const CAMERAS: &str = r#"{"cameras":[]}"#;

fn state_of(body: &str) -> SessionState {
    SessionState::from_bootstrap(
        serde_json::from_str::<Bootstrap>(body).map_err(|_| ApiError::Decode),
    )
}

/// The replayed GET is the same request (URL with its path parameter, no body) with exactly one CSRF header, the new one.
#[test]
fn the_replayed_get_is_byte_identical_but_for_the_token() {
    let s = Script::new(vec![
        reply(403, CSRF, None),
        boot("NEW"),
        reply(200, r#"{"id":"c1","name":"x"}"#, None),
    ]);
    let _ = block_on(call_with_csrf_refresh::<_, serde_json::Value, ()>(
        &&s,
        "OLD",
        &GET_CAMERA,
        &[("id", "cam-1")],
        &[],
        None,
    ));
    let seen = s.seen.borrow();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].url, seen[2].url);
    assert_eq!(seen[1].url, path(&GET_SESSION));
    assert_eq!(seen[2].method, Method::Get);
    assert!(seen[2].body.is_none());
    let csrf_headers = seen[2]
        .headers
        .iter()
        .filter(|(k, _)| *k == CSRF_HEADER)
        .count();
    assert_eq!(csrf_headers, 1);
    assert_eq!(s.csrf_of(2).as_deref(), Some("NEW"));
    let others = |r: &Request| {
        r.headers
            .iter()
            .filter(|(k, _)| *k != CSRF_HEADER)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(others(&seen[0]), others(&seen[2]));
}

/// A replay answered 401 ends the session even though a bootstrap was refetched: the caller applies the refresh and
/// then the error, and must land on Anonymous.
#[test]
fn a_replay_answered_401_ends_the_session_after_the_refresh_is_applied() {
    let s = Script::new(vec![
        reply(403, CSRF, None),
        boot("NEW"),
        reply(401, "{}", None),
    ]);
    let r = block_on(call_with_csrf_refresh::<_, CameraList, ()>(
        &&s,
        "OLD",
        &LIST_CAMERAS,
        &[],
        &[],
        None,
    ));
    let err = r.result.as_ref().map(|_| ()).expect_err("401");
    assert_eq!(err, &ApiError::Unauthenticated);
    let before = state_of(&boot_body("ann", "viewer", "OLD", "production"));
    let after = before.after_refresh(r.refetched.as_ref()).after_error(err);
    assert_eq!(after, SessionState::Anonymous);
}

/// The logout flow of `app.rs`, natively: a `csrf_failed` logout whose refetch answers 401 signs out; one whose refetch
/// succeeds stays signed in as the refetched user and reports Failed.
#[test]
fn the_logout_flow_after_csrf_failed_signs_out_or_fails_visibly() {
    let before = state_of(&boot_body("ann", "viewer", "OLD", "production"));
    let s = Script::new(vec![reply(403, CSRF, None), reply(401, "{}", None)]);
    let r = block_on(call_with_csrf_refresh::<_, (), ()>(
        &&s,
        "OLD",
        &LOGOUT,
        &[],
        &[],
        None,
    ));
    assert!(r.refetched.is_none());
    assert_eq!(
        LogoutOutcome::from_result(&r.result),
        LogoutOutcome::SignedOut
    );
    assert_eq!(s.count(), 2);

    let bob = boot_body("bob", "admin", "BOB", "weird-env-\u{202e}");
    let s = Script::new(vec![
        reply(403, CSRF, None),
        reply(200, &bob, None),
        reply(204, "", None),
    ]);
    let r = block_on(call_with_csrf_refresh::<_, (), ()>(
        &&s,
        "OLD",
        &LOGOUT,
        &[],
        &[],
        None,
    ));
    assert_eq!(LogoutOutcome::from_result(&r.result), LogoutOutcome::Failed);
    assert_eq!(s.count(), 2, "the logout is not replayed");
    let after = before.after_refresh(r.refetched.as_ref());
    match &after {
        SessionState::Active(i) => {
            assert_eq!((i.user.as_str(), i.role.as_str()), ("bob", "admin"));
            assert_eq!(i.environment, Environment::Other);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(after.csrf_token().as_deref(), Some("BOB"));
}

/// Debug of a Refreshed whose result is itself a Bootstrap prints neither token.
#[test]
fn a_refreshed_bootstrap_result_never_prints_either_token() {
    let s = Script::new(vec![
        reply(403, CSRF, None),
        boot("REFETCHED-TOKEN-XYZ"),
        reply(
            200,
            &boot_body("ann", "viewer", "REPLAY-TOKEN-XYZ", "production"),
            None,
        ),
    ]);
    let r = block_on(call_with_csrf_refresh::<_, Bootstrap, ()>(
        &&s,
        "OLD-TOKEN-XYZ",
        &GET_SESSION,
        &[],
        &[],
        None,
    ));
    assert!(r.result.is_ok());
    let shown = format!("{r:?}");
    for t in ["REFETCHED-TOKEN-XYZ", "REPLAY-TOKEN-XYZ", "OLD-TOKEN-XYZ"] {
        assert!(!shown.contains(t), "{shown}");
    }
}

/// A refetch answered with an empty 200 or a 204 is not a bootstrap: the first error stands, nothing is replayed.
#[test]
fn an_empty_refetch_is_not_a_bootstrap() {
    for second in [
        reply(204, "", None),
        reply(200, "", None),
        reply(200, "{}", None),
    ] {
        let s = Script::new(vec![
            reply(403, CSRF, None),
            second,
            reply(200, CAMERAS, None),
        ]);
        let r = block_on(call_with_csrf_refresh::<_, CameraList, ()>(
            &&s,
            "OLD",
            &LIST_CAMERAS,
            &[],
            &[],
            None,
        ));
        assert_eq!(
            r.result.as_ref().map(|_| ()).map_err(Clone::clone),
            Err(ApiError::Status(403))
        );
        assert!(r.refetched.is_none());
        assert_eq!(s.count(), 2);
    }
}

/// Error-code edge cases: duplicate keys, extra fields, JSON escapes, a BOM, trailing garbage.
#[test]
fn error_code_parsing_edges() {
    for (body, want) in [
        (r#"{"error":"csrf_failed","error":"x"}"#, None),
        (
            r#"{"error":"csrf_failed","detail":"x"}"#,
            Some("csrf_failed"),
        ),
        (r#"{"error":"csrf\u005ffailed"}"#, Some("csrf_failed")),
        ("\u{feff}{\"error\":\"csrf_failed\"}", None),
        (r#"{"error":"csrf_failed"} trailing"#, None),
        (r#"{"error":null}"#, None),
    ] {
        assert_eq!(
            parse_error_code(body.as_bytes()).as_deref(),
            want,
            "{body:?}"
        );
    }
}

/// A transient 503 whose retry is answered `503`, then `csrf_failed`: two requests, one wait.
#[test]
fn bootstrap_503_csrf_503_is_two_requests_one_wait() {
    let s = Script::new(vec![
        reply(503, STANDIN, Some("3")),
        reply(503, STANDIN, Some("4")),
        reply(403, CSRF, None),
        boot("T"),
    ]);
    let w = Waits::default();
    let r = block_on(fetch_bootstrap(&&s, &&w));
    assert_eq!(r, Err(ApiError::Status(503)));
    assert_eq!(SessionState::from_bootstrap(r), SessionState::Unavailable);
    assert_eq!(s.count(), 2);
    assert_eq!(*w.0.borrow(), vec![3]);
}

/// A transport failure, an oversized body or a decode failure on the retry is the retry's error, after one wait.
#[test]
fn the_retry_reports_its_own_failure() {
    for (second, want) in [
        (
            Err(TransportError::Network),
            ApiError::Transport(TransportError::Network),
        ),
        (reply(200, "nope", None), ApiError::Decode),
        (reply(401, "{}", None), ApiError::Unauthenticated),
    ] {
        let s = Script::new(vec![reply(503, STANDIN, Some("1")), second, boot("T")]);
        let w = Waits::default();
        assert_eq!(block_on(fetch_bootstrap(&&s, &&w)), Err(want));
        assert_eq!(s.count(), 2);
        assert_eq!(w.0.borrow().len(), 1);
    }
}

/// `parse_error_code` documents "a body that is not `{"error":"<code>"}` is None", but serde's derived struct also
/// accepts a JSON array in field order, so `["csrf_failed"]` reads as the code `csrf_failed`.
#[test]
fn an_array_body_is_not_an_error_object() {
    assert_eq!(parse_error_code(br#"["csrf_failed"]"#), None);
    assert_eq!(parse_error_code(br#"["origin_not_allowed"]"#), None);
}
