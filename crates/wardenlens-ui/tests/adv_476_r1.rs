//! Adversary round 1 for #476: `Retry-After` and `csrf_failed` recovery of the UI API client, driven through a scripted
//! transport and a counting sleeper. Every test counts requests and sleeps exactly. Public API only.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use serde::Serialize;
use serde::de::DeserializeOwned;
use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Request, Response, Transport, TransportError, parse_error_code,
    parse_retry_after,
};
use wardenlens_ui::api::ops::{LIST_CAMERAS, LOGIN, LOGOUT, Method, Op};
use wardenlens_ui::api::resilience::{
    MAX_RETRY_AFTER_SECS, SessionClient, Sleeper, fetch_bootstrap,
};
use wardenlens_ui::api::types::{Bootstrap, CameraList};
use wardenlens_ui::session::{SessionState, StateCell};

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

/// The page's session: a shared cell holding the real `SessionState`, so the real transitions run (#666: these suites
/// moved from `call_with_csrf_refresh` onto the one entry pages use, `SessionClient`).
#[derive(Clone)]
struct Cell(Rc<RefCell<SessionState>>);

impl StateCell for Cell {
    fn read(&self) -> Option<SessionState> {
        Some(self.0.borrow().clone())
    }
    fn modify(&self, change: impl FnOnce(&SessionState) -> SessionState) {
        let next = change(&self.0.borrow());
        *self.0.borrow_mut() = next;
    }
}

/// A page signed in as ann with CSRF token `token`.
fn page(token: &str) -> Cell {
    Cell(Rc::new(RefCell::new(SessionState::from_bootstrap(
        serde_json::from_str::<Bootstrap>(&boot_body("ann", "viewer", token, "production"))
            .map_err(|_| ApiError::Decode),
    ))))
}

/// The CSRF token the page's session holds now.
fn token(page: &Cell) -> Option<String> {
    page.0.borrow().csrf_token()
}

/// One call through the entry of a page, over the script.
fn call<R: DeserializeOwned, B: Serialize>(
    s: &Script,
    page: &Cell,
    op: &Op,
    body: Option<&B>,
) -> Result<R, ApiError> {
    block_on(SessionClient::new(s, page.clone()).call::<R, B>(op, &[], &[], body))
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
    fn methods(&self) -> Vec<Method> {
        self.seen.borrow().iter().map(|r| r.method).collect()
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

// ---- Retry-After at the bootstrap

#[test]
fn retry_after_zero_retries_once_with_one_zero_wait() {
    let s = Script::new(vec![reply(503, STANDIN, Some("0")), boot("T")]);
    let w = Waits::default();
    assert!(block_on(fetch_bootstrap(&&s, &&w)).is_ok());
    assert_eq!(s.count(), 2);
    assert_eq!(*w.0.borrow(), vec![0]);
}

#[test]
fn retry_after_zero_twice_is_still_exactly_one_retry() {
    let s = Script::new(vec![
        reply(503, STANDIN, Some("0")),
        reply(503, STANDIN, Some("0")),
        reply(503, STANDIN, Some("0")),
        boot("T"),
    ]);
    let w = Waits::default();
    assert_eq!(
        block_on(fetch_bootstrap(&&s, &&w)),
        Err(ApiError::Status(503))
    );
    assert_eq!(s.count(), 2);
    assert_eq!(w.0.borrow().len(), 1);
}

#[test]
fn hostile_or_unparseable_retry_after_never_waits_or_polls() {
    let huge = "9".repeat(10_000);
    for junk in [
        "4294967295",
        "4294967296",
        huge.as_str(),
        "-1",
        "-0",
        "Wed, 21 Oct 2026 07:28:00 GMT",
        " 5",
        "5 ",
        "\t5",
        "5\r\n",
        "5, 5",
        "5,5",
        "\u{FF15}",
        "5\u{0}",
    ] {
        let s = Script::new(vec![reply(503, STANDIN, Some(junk)), boot("T")]);
        let w = Waits::default();
        assert_eq!(
            block_on(fetch_bootstrap(&&s, &&w)),
            Err(ApiError::Status(503)),
            "{junk:?}"
        );
        assert_eq!(s.count(), 1, "{junk:?}");
        assert!(w.0.borrow().is_empty(), "{junk:?}");
    }
}

#[test]
fn every_parsed_delay_is_capped_before_the_wait() {
    for given in [
        "1",
        "9",
        "10",
        "11",
        "600",
        "86400",
        "999999999",
        "000000011",
    ] {
        let s = Script::new(vec![reply(503, STANDIN, Some(given)), boot("T")]);
        let w = Waits::default();
        assert!(block_on(fetch_bootstrap(&&s, &&w)).is_ok(), "{given}");
        let waits = w.0.borrow();
        assert_eq!(waits.len(), 1, "{given}");
        assert!(waits[0] <= MAX_RETRY_AFTER_SECS, "{given}");
        assert_eq!(
            Some(waits[0]),
            parse_retry_after(given).map(|v| v.min(MAX_RETRY_AFTER_SECS))
        );
    }
}

#[test]
fn a_503_then_csrf_failed_at_bootstrap_stops_after_two_requests() {
    let s = Script::new(vec![
        reply(503, STANDIN, Some("5")),
        reply(403, CSRF, None),
        reply(503, STANDIN, Some("5")),
        boot("T"),
    ]);
    let w = Waits::default();
    assert_eq!(
        block_on(fetch_bootstrap(&&s, &&w)),
        Err(ApiError::Status(403))
    );
    assert_eq!(s.count(), 2);
    assert_eq!(*w.0.borrow(), vec![5]);
}

#[test]
fn a_retry_after_on_a_non_503_or_a_success_is_ignored() {
    for status in [200u16, 429, 500, 502, 504] {
        let first = if status == 200 {
            reply(200, &boot_body("a", "viewer", "T", "production"), Some("5"))
        } else {
            reply(status, STANDIN, Some("5"))
        };
        let s = Script::new(vec![first, boot("T")]);
        let w = Waits::default();
        let _ = block_on(fetch_bootstrap(&&s, &&w));
        assert_eq!(s.count(), 1, "{status}");
        assert!(w.0.borrow().is_empty(), "{status}");
    }
}

// ---- csrf_failed

#[test]
fn a_get_that_keeps_failing_csrf_makes_exactly_three_requests() {
    let s = Script::new(vec![
        reply(403, CSRF, None),
        boot("NEW"),
        reply(403, CSRF, None),
        boot("NEWER"),
        reply(403, CSRF, None),
        boot("NEWEST"),
        reply(200, CAMERAS, None),
    ]);
    let p = page("OLD");
    let r = call::<CameraList, ()>(&s, &p, &LIST_CAMERAS, None);
    assert_eq!(
        r.as_ref().map(|_| ()).map_err(Clone::clone),
        Err(ApiError::Status(403))
    );
    assert_eq!(s.count(), 3);
    assert_eq!(s.csrf_of(0).as_deref(), Some("OLD"));
    assert_eq!(s.csrf_of(2).as_deref(), Some("NEW"));
}

#[test]
fn a_refetch_that_itself_fails_csrf_stops_with_the_first_error() {
    let s = Script::new(vec![
        reply(403, CSRF, None),
        reply(403, CSRF, None),
        reply(200, CAMERAS, None),
    ]);
    let p = page("OLD");
    let r = call::<CameraList, ()>(&s, &p, &LIST_CAMERAS, None);
    assert_eq!(
        r.as_ref().map(|_| ()).map_err(Clone::clone),
        Err(ApiError::Status(403))
    );
    assert_eq!(token(&p).as_deref(), Some("OLD"), "no new token adopted");
    assert_eq!(s.count(), 2);
}

#[test]
fn a_transient_503_on_the_refetch_is_not_waited_for() {
    let s = Script::new(vec![
        reply(403, CSRF, None),
        reply(503, STANDIN, Some("5")),
        boot("NEW"),
        reply(200, CAMERAS, None),
    ]);
    let p = page("OLD");
    let r = call::<CameraList, ()>(&s, &p, &LIST_CAMERAS, None);
    assert_eq!(
        r.as_ref().map(|_| ()).map_err(Clone::clone),
        Err(ApiError::Status(403))
    );
    assert_eq!(s.count(), 2);
}

#[test]
fn a_post_with_a_body_is_sent_once_after_csrf_failed() {
    let body = serde_json::json!({"username": "a", "password": "b"});
    let s = Script::new(vec![
        reply(403, CSRF, None),
        boot("NEW"),
        reply(200, &boot_body("a", "viewer", "X", "production"), None),
    ]);
    let p = page("OLD");
    let r = call::<Bootstrap, _>(&s, &p, &LOGIN, Some(&body));
    assert_eq!(
        r.as_ref().map(|_| ()).map_err(Clone::clone),
        Err(ApiError::Status(403))
    );
    assert_eq!(
        token(&p).as_deref(),
        Some("NEW"),
        "the new token is handed back"
    );
    assert_eq!(s.methods(), [Method::Post, Method::Get]);
}

#[test]
fn near_miss_csrf_codes_never_refetch() {
    let ten_kb = format!(r#"{{"error":"csrf_failed{}"}}"#, "a".repeat(10 * 1024));
    let ten_kb_alone = format!(r#"{{"error":"{}"}}"#, "c".repeat(10 * 1024));
    for body in [
        r#"{"error":"csrf_failed "}"#,
        r#"{"error":" csrf_failed"}"#,
        r#"{"error":"csrf_failed\u0000"}"#,
        r#"{"error":"csrf_failed\n"}"#,
        r#"{"error":"Csrf_failed"}"#,
        r#"{"error":"ｃsrf_failed"}"#,
        r#"{"error":"csrf_faileḋ"}"#,
        "{\"error\":\"\\u202ecsrf_failed\"}",
        r#"{"error":["csrf_failed"]}"#,
        r#"{"error":{"code":"csrf_failed"}}"#,
        r#"{"code":"csrf_failed"}"#,
        r#"{"error":"origin_not_allowed","error":"csrf_failed"}"#,
        "csrf_failed",
        r#""csrf_failed""#,
        ten_kb.as_str(),
        ten_kb_alone.as_str(),
    ] {
        let s = Script::new(vec![
            reply(403, body, None),
            boot("NEW"),
            reply(200, CAMERAS, None),
        ]);
        let p = page("OLD");
        let r = call::<CameraList, ()>(&s, &p, &LIST_CAMERAS, None);
        assert_eq!(
            r.as_ref().map(|_| ()).map_err(Clone::clone),
            Err(ApiError::Status(403)),
            "{body:?}"
        );
        assert_eq!(token(&p).as_deref(), Some("OLD"), "{body:?}");
        assert_eq!(s.count(), 1, "{body:?}");
    }
}

#[test]
fn csrf_failed_on_another_status_never_refetches() {
    for status in [400u16, 401, 404, 409, 419, 429, 500, 503] {
        let s = Script::new(vec![reply(status, CSRF, None), boot("NEW")]);
        let p = page("OLD");
        let r = call::<(), ()>(&s, &p, &LOGOUT, None);
        assert!(r.is_err());
        // A `401` ends the session (no token); every other status leaves the token alone and re-fetches nothing.
        let want = if status == 401 { None } else { Some("OLD") };
        assert_eq!(token(&p).as_deref(), want, "{status}");
        assert_eq!(s.count(), 1, "{status}");
    }
}

#[test]
fn the_error_code_of_a_huge_body_is_rejected() {
    let body = format!(r#"{{"error":"{}"}}"#, "a".repeat(10 * 1024));
    assert_eq!(parse_error_code(body.as_bytes()), None);
}

/// After a `csrf_failed`, the bootstrap the UI refetches is the session's truth. When it names another user or role
/// (the cookie changed in another tab), the UI state after the call must match that bootstrap, not keep the old
/// user with the new user's token. `SessionClient` hands the re-fetched bootstrap to the page's session (`adopt`), as here.
#[test]
fn the_state_after_a_csrf_refetch_matches_the_refetched_bootstrap() {
    let refetched = boot_body("bob", "admin", "BOBTOKEN", "staging");
    let s = Script::new(vec![reply(403, CSRF, None), reply(200, &refetched, None)]);
    let p = page("ANNTOKEN");
    let r = call::<(), ()>(&s, &p, &LOGOUT, None);
    assert_eq!(
        r,
        Err(ApiError::Status(403)),
        "an unsafe call is not replayed"
    );
    let truth =
        SessionState::from_bootstrap(Ok(serde_json::from_str::<Bootstrap>(&refetched).expect("b")));
    assert_eq!(*p.0.borrow(), truth);
}
