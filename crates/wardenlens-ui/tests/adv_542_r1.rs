//! #542 round 1 adversary: the one session-aware entry (`SessionClient`) against sessions that change while a call is in
//! flight, and the bounds of the `csrf_failed` recovery. Public API only; a scripted transport answers each request and may
//! change the page's session just before it answers (what a concurrent call, a logout or a sign-in does meanwhile).

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::indexing_slicing,
    reason = "test code: a failing helper must fail the test loudly"
)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Request, Response, Transport, TransportError,
};
use wardenlens_ui::api::ops::{GET_SESSION, LIST_CAMERAS, LOGOUT};
use wardenlens_ui::api::resilience::SessionClient;
use wardenlens_ui::api::types::Bootstrap;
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

fn boot_body(user: &str, role: &str, token: &str) -> String {
    format!(
        r#"{{"user":{{"name":"{user}","role":"{role}"}},"csrf_token":"{token}","environment":"production","idle_expires_at_ms":1,"absolute_expires_at_ms":2}}"#
    )
}

fn active(user: &str, role: &str, token: &str) -> SessionState {
    SessionState::from_bootstrap(
        serde_json::from_str::<Bootstrap>(&boot_body(user, role, token))
            .map_err(|_| ApiError::Decode),
    )
}

fn cell(state: SessionState) -> Cell {
    Cell(Rc::new(RefCell::new(state)))
}

type Reply = Result<Response, TransportError>;
type Before = (usize, Box<dyn Fn()>);

#[expect(
    clippy::unnecessary_wraps,
    reason = "the script holds transport results"
)]
fn reply(status: u16, body: &str) -> Reply {
    Ok(Response {
        status,
        body: body.as_bytes().to_vec(),
        retry_after: None,
    })
}

fn boot(user: &str, role: &str, token: &str) -> Reply {
    reply(200, &boot_body(user, role, token))
}

const CSRF: &str = r#"{"error":"csrf_failed"}"#;
const CAMERAS: &str = r#"{"cameras":[]}"#;

struct Script {
    replies: RefCell<VecDeque<Reply>>,
    seen: RefCell<Vec<Request>>,
    before: RefCell<Option<Before>>,
}

impl Script {
    fn new(replies: Vec<Reply>) -> Self {
        Self {
            replies: RefCell::new(replies.into()),
            seen: RefCell::new(Vec::new()),
            before: RefCell::new(None),
        }
    }
    fn count(&self) -> usize {
        self.seen.borrow().len()
    }
    fn headers_of(&self, n: usize) -> Vec<String> {
        self.seen.borrow()[n]
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(CSRF_HEADER))
            .map(|(_, v)| v.clone())
            .collect()
    }
    fn url_of(&self, n: usize) -> String {
        self.seen.borrow()[n].url.clone()
    }
}

impl Transport for &Script {
    fn send(&self, req: Request) -> impl Future<Output = Reply> {
        let n = self.seen.borrow().len();
        self.seen.borrow_mut().push(req);
        if let Some((at, action)) = &*self.before.borrow()
            && *at == n
        {
            action();
        }
        let next = self
            .replies
            .borrow_mut()
            .pop_front()
            .unwrap_or(Err(TransportError::Network));
        std::future::ready(next)
    }
}

fn token_of(cell: &Cell) -> Option<String> {
    cell.read().and_then(|s| s.csrf_token())
}

// ---- adopt after the repeat ------------------------------------------------------------------------------------------

/// A GET of ann's page gets `403 csrf_failed`; the bootstrap re-fetch returns ann's session (token `ANN-2`). While the
/// repeat is in flight, the tab signs out and bob signs in (token `BOB`). The repeat answers 200. The re-fetched bootstrap
/// is older than bob's sign-in: adopting it after the repeat turns bob's tab back into ann's (dead) session, with ann's
/// identity and role. The old code adopted nothing on a GET, and the logout adopted at once after the re-fetch, never
/// across an awaited repeat.
#[test]
fn a_bootstrap_refetched_before_a_newer_sign_in_does_not_replace_it_after_the_repeat() {
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("ann", "admin", "ANN-2"),
        reply(200, CAMERAS),
    ]);
    let session = cell(active("ann", "admin", "ANN-1"));
    let tab = session.clone();
    *script.before.borrow_mut() = Some((
        2,
        Box::new(move || *tab.0.borrow_mut() = active("bob", "viewer", "BOB")),
    ));
    let client = SessionClient::new(&script, session.clone());
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(script.count(), 3);
    assert_eq!(
        *session.0.borrow(),
        active("bob", "viewer", "BOB"),
        "a stale bootstrap of an earlier session replaced the newer sign-in"
    );
}

/// Two GETs of one page hit `csrf_failed` (the key was rotated). The first one recovers and adopts `NEW`. The second one's
/// repeat, sent with `NEW` (the session's current token), is answered `401`: the session was revoked. The repeat was made
/// under the session the page holds, so the session must end. The hook carries only the token read when the call started
/// (`OLD`), so the `401` of a request made under the current token is ignored and the page stays signed in.
#[test]
fn a_401_on_the_repeat_ends_the_session_even_when_a_concurrent_call_adopted_the_new_token() {
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("ann", "viewer", "NEW"),
        reply(401, "{}"),
    ]);
    let session = cell(active("ann", "viewer", "OLD"));
    let other_call = session.clone();
    // The concurrent call's adopt lands before this repeat is answered.
    *script.before.borrow_mut() = Some((
        2,
        Box::new(move || *other_call.0.borrow_mut() = active("ann", "viewer", "NEW")),
    ));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Unauthenticated));
    assert_eq!(script.headers_of(2), vec!["NEW".to_owned()]);
    assert_eq!(
        *session.0.borrow(),
        SessionState::Anonymous,
        "a 401 answering a request sent with the session's own current token was ignored"
    );
}

// ---- bounds and paths that should hold (coverage) --------------------------------------------------------------------

/// The re-fetch itself answered `csrf_failed`: the first error stands, nothing is repeated, nothing adopted.
#[test]
fn a_refetch_answered_csrf_failed_is_not_followed_by_a_repeat() {
    let script = Script::new(vec![
        reply(403, CSRF),
        reply(403, CSRF),
        reply(200, CAMERAS),
    ]);
    let session = cell(active("ann", "viewer", "OLD"));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Status(403)));
    assert_eq!(script.count(), 2);
    assert_eq!(token_of(&session).as_deref(), Some("OLD"));
}

/// A re-fetch that fails with a 5xx or the network: the first error stands, nothing repeated, the session kept.
#[test]
fn a_refetch_that_fails_otherwise_keeps_the_session_and_the_first_error() {
    for second in [
        reply(500, "{}"),
        reply(503, "{}"),
        Err(TransportError::Network),
    ] {
        let script = Script::new(vec![reply(403, CSRF), second]);
        let session = cell(active("ann", "viewer", "OLD"));
        let client = SessionClient::new(&script, session.clone());
        let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
        assert_eq!(result, Err(ApiError::Status(403)));
        assert_eq!(script.count(), 2);
        assert_eq!(*session.0.borrow(), active("ann", "viewer", "OLD"));
    }
}

/// The event socket's re-check is itself `GET /session`: a `csrf_failed` on it is bounded (three requests at most).
#[test]
fn the_session_recheck_answered_csrf_failed_is_bounded() {
    let script = Script::new(vec![
        reply(403, CSRF),
        reply(403, CSRF),
        reply(403, CSRF),
        reply(403, CSRF),
    ]);
    let session = cell(active("ann", "viewer", "OLD"));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<Bootstrap>(&GET_SESSION, &[], &[]));
    assert_eq!(result.map(|_| ()), Err(ApiError::Status(403)));
    assert!(script.count() <= 3, "{} requests", script.count());
}

/// Not signed in: a `csrf_failed` GET may recover, but the re-fetched bootstrap never signs the page in.
#[test]
fn an_anonymous_page_is_never_signed_in_by_a_refetch() {
    for state in [
        SessionState::Anonymous,
        SessionState::Loading,
        SessionState::Failed,
        SessionState::Unavailable,
    ] {
        let script = Script::new(vec![
            reply(403, CSRF),
            boot("ann", "admin", "NEW"),
            reply(200, CAMERAS),
        ]);
        let session = cell(state.clone());
        let client = SessionClient::new(&script, session.clone());
        let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
        assert_eq!(script.headers_of(0), Vec::<String>::new());
        assert_eq!(*session.0.borrow(), state);
    }
}

/// Every request of one call carries at most one CSRF header, and the bootstrap re-fetch is a GET of `/session`.
#[test]
fn no_request_of_a_recovering_call_carries_two_headers() {
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("ann", "viewer", "NEW"),
        reply(200, CAMERAS),
    ]);
    let session = cell(active("ann", "viewer", "OLD"));
    let client = SessionClient::new(&script, session);
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    for n in 0..script.count() {
        assert!(script.headers_of(n).len() <= 1, "request {n}");
    }
    assert!(script.url_of(1).ends_with("/api/v1/session"));
}

/// The logout's `csrf_failed` with a re-fetch that says another user signed in (another tab): the state becomes that
/// user, the logout is not repeated, and the error is returned (the old `TopBar` semantics).
#[test]
fn a_logout_refetch_adopts_the_cookie_user_and_is_not_replayed() {
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("bob", "viewer", "BOB"),
        reply(204, ""),
    ]);
    let session = cell(active("ann", "admin", "ANN"));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.call::<(), ()>(&LOGOUT, &[], &[], None));
    assert_eq!(result, Err(ApiError::Status(403)));
    assert_eq!(script.count(), 2);
    assert_eq!(*session.0.borrow(), active("bob", "viewer", "BOB"));
}

/// A logout whose re-fetch is `401`: the session ends, nothing is repeated.
#[test]
fn a_logout_refetch_answered_401_ends_the_session() {
    let script = Script::new(vec![reply(403, CSRF), reply(401, "{}"), reply(204, "")]);
    let session = cell(active("ann", "admin", "ANN"));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.call::<(), ()>(&LOGOUT, &[], &[], None));
    assert_eq!(result, Err(ApiError::Unauthenticated));
    assert_eq!(script.count(), 2);
    assert_eq!(*session.0.borrow(), SessionState::Anonymous);
}

/// A late `401` on the re-fetch of a call of an old session does not end a newer sign-in.
#[test]
fn a_late_401_of_the_refetch_does_not_end_a_newer_sign_in() {
    let script = Script::new(vec![reply(403, CSRF), reply(401, "{}")]);
    let session = cell(active("ann", "viewer", "OLD"));
    let tab = session.clone();
    *script.before.borrow_mut() = Some((
        1,
        Box::new(move || *tab.0.borrow_mut() = active("bob", "viewer", "BOB")),
    ));
    let client = SessionClient::new(&script, session.clone());
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(*session.0.borrow(), active("bob", "viewer", "BOB"));
}
