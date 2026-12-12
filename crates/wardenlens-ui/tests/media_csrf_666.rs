//! #666: the recovery of a media `GET` (clip, recap, live HTTP) that the server refuses `403 csrf_failed` after
//! `wardenlens auth rotate-csrf-key` (ADR 0009 section 4.3). The browser fetchers (`recorded.rs::fetch_media`,
//! `player.rs::session_loop`) are wasm-only; what they run is [`media_csrf_stale`] (the decision) and
//! [`SessionClient::recover_csrf`] (the one bootstrap re-fetch, adopted only while the session still holds the captured
//! token), which these tests drive through a scripted transport and a plain-cell session. Every request is counted.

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
use wardenlens_ui::api::resilience::{Recovery, SessionClient, media_csrf_stale};
use wardenlens_ui::api::types::{Bootstrap, Secret};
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

fn boot_body(user: &str, token: &str) -> String {
    format!(
        r#"{{"user":{{"name":"{user}","role":"viewer"}},"csrf_token":"{token}","environment":"production","idle_expires_at_ms":1,"absolute_expires_at_ms":2}}"#
    )
}

fn active(user: &str, token: &str) -> SessionState {
    SessionState::from_bootstrap(
        serde_json::from_str::<Bootstrap>(&boot_body(user, token)).map_err(|_| ApiError::Decode),
    )
}

fn cell(state: SessionState) -> Cell {
    Cell(Rc::new(RefCell::new(state)))
}

type Reply = Result<Response, TransportError>;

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

/// A request index and what runs before it is answered.
type Before = (usize, Box<dyn Fn()>);

struct Script {
    replies: RefCell<VecDeque<Reply>>,
    seen: RefCell<Vec<Request>>,
    /// Runs before the n-th request is answered: a sign-in in another tab.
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
            .filter(|(k, _)| *k == CSRF_HEADER)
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

const CSRF: &str = r#"{"error":"csrf_failed"}"#;

/// TEST-9: the decision over every status the media routes answer and every error code they carry. Only `403
/// csrf_failed` is a stale token; `origin_not_allowed` (a fresh token cannot change the page's origin), the transport
/// refusals the live tile handles itself, a plain `403` and every other status are not.
#[test]
fn only_a_403_csrf_failed_is_a_stale_token() {
    let statuses = [
        200_u16, 204, 206, 301, 400, 401, 403, 404, 409, 413, 416, 429, 500, 502, 503, 504,
    ];
    let codes = [
        None,
        Some(""),
        Some("csrf_failed"),
        Some("CSRF_FAILED"),
        Some("csrf_failed "),
        Some("origin_not_allowed"),
        Some("transport_not_allowed"),
        Some("use_ws"),
        Some("unavailable"),
        Some("rate_limited"),
    ];
    for status in statuses {
        for code in codes {
            let want = status == 403 && code == Some("csrf_failed");
            assert_eq!(media_csrf_stale(status, code), want, "{status} {code:?}");
        }
    }
}

/// The re-fetch is one `GET /session` that carries the captured token like every request; it adopts the new bootstrap
/// while the page still holds the captured token, hands the new token back for the repeat, and sends nothing else.
#[test]
fn recovery_refetches_once_adopts_and_hands_back_the_new_token() {
    let script = Script::new(vec![reply(200, &boot_body("ann", "NEW"))]);
    let session = cell(active("ann", "OLD"));
    let client = SessionClient::new(&script, session.clone());
    let recovered = block_on(client.recover_csrf(Some("OLD")));
    assert_eq!(recovered, Recovery::Fresh(Secret::new("NEW".to_owned())));
    assert_eq!(script.count(), 1, "one re-fetch, never a repeat of its own");
    assert!(script.url_of(0).ends_with("/api/v1/session"));
    assert_eq!(script.headers_of(0), vec!["OLD".to_owned()]);
    assert_eq!(*session.0.borrow(), active("ann", "NEW"));
}

/// A sign-in that landed since the media request was sent (another token) is newer than the re-fetched bootstrap and
/// stays; the caller still gets the cookie's token for its one repeat.
#[test]
fn a_newer_sign_in_is_not_overwritten_by_the_recovery() {
    let script = Script::new(vec![reply(200, &boot_body("ann", "NEW"))]);
    let session = cell(active("ann", "OLD"));
    let tab = session.clone();
    *script.before.borrow_mut() = Some((
        0,
        Box::new(move || *tab.0.borrow_mut() = active("bob", "BOB")),
    ));
    let client = SessionClient::new(&script, session.clone());
    assert_eq!(
        block_on(client.recover_csrf(Some("OLD"))),
        Recovery::Fresh(Secret::new("NEW".to_owned()))
    );
    assert_eq!(*session.0.borrow(), active("bob", "BOB"));
}

/// A `401` on the re-fetch ends the session the request was made under, and nothing is adopted or repeated.
#[test]
fn a_401_on_the_refetch_ends_the_session_it_was_made_under() {
    let script = Script::new(vec![reply(401, "{}")]);
    let session = cell(active("ann", "OLD"));
    let client = SessionClient::new(&script, session.clone());
    assert_eq!(
        block_on(client.recover_csrf(Some("OLD"))),
        Recovery::SessionEnded
    );
    assert_eq!(*session.0.borrow(), SessionState::Anonymous);
    assert_eq!(script.count(), 1);
}

/// A `401` that answers the re-fetch of a request made under an older token leaves a newer sign-in alone.
#[test]
fn a_late_401_on_the_refetch_does_not_end_a_newer_sign_in() {
    let script = Script::new(vec![reply(401, "{}")]);
    let session = cell(active("bob", "BOB"));
    let client = SessionClient::new(&script, session.clone());
    assert_eq!(
        block_on(client.recover_csrf(Some("OLD"))),
        Recovery::SessionEnded
    );
    assert_eq!(*session.0.borrow(), active("bob", "BOB"));
}

/// Any other failure of the re-fetch (network, a server error, a `csrf_failed` of its own, an undecodable body) leaves the
/// session as it is and tells the caller to show the original refusal. One request each: no loop.
#[test]
fn a_failed_refetch_changes_nothing_and_is_not_retried() {
    let failures: Vec<Reply> = vec![
        Err(TransportError::Network),
        reply(500, "{}"),
        reply(503, "{}"),
        reply(403, CSRF),
        reply(200, "not json"),
        reply(404, "{}"),
    ];
    for failure in failures {
        let script = Script::new(vec![failure]);
        let session = cell(active("ann", "OLD"));
        let client = SessionClient::new(&script, session.clone());
        assert_eq!(block_on(client.recover_csrf(Some("OLD"))), Recovery::Failed);
        assert_eq!(script.count(), 1);
        assert_eq!(*session.0.borrow(), active("ann", "OLD"));
    }
}

/// A request made while nobody was signed in sends no header and adopts into no session.
#[test]
fn a_recovery_with_no_captured_token_sends_no_header() {
    let script = Script::new(vec![reply(200, &boot_body("ann", "NEW"))]);
    let session = cell(SessionState::Anonymous);
    let client = SessionClient::new(&script, session.clone());
    assert_eq!(
        block_on(client.recover_csrf(None)),
        Recovery::Fresh(Secret::new("NEW".to_owned()))
    );
    assert_eq!(script.headers_of(0), Vec::<String>::new());
    assert_eq!(*session.0.borrow(), SessionState::Anonymous);
}

/// `Debug` of a recovery prints no token, so a log line or a failed assertion cannot leak it.
#[test]
fn a_recovery_never_prints_its_token() {
    let shown = format!(
        "{:?}",
        Recovery::Fresh(Secret::new("SECRET-NEW-TOKEN".to_owned()))
    );
    assert!(!shown.contains("SECRET-NEW-TOKEN"), "{shown}");
}
