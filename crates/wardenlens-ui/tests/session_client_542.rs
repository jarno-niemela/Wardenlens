//! #542: the one session-aware API entry (`SessionClient`, which `session::authed_client` builds for every page), driven
//! through a scripted transport and a plain-cell session. Public API only. Every request is counted exactly.
//!
//! * Every operation a page calls carries the CSRF header of the session **as it is when the call starts** (ADR 0009
//!   section 4.3), `GET` included.
//! * A `GET` that fails `403 csrf_failed` re-fetches the bootstrap once and repeats once; a second `csrf_failed` stops.
//! * A `401` anywhere in the call ends the session the call was made under, and no other.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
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
    ApiError, CSRF_HEADER, CallFailure, FRESH_HEADER, Request, Response, Transport, TransportError,
};
use wardenlens_ui::api::ops::{
    ADD_USER, CHANGE_OWN_PASSWORD, CHANGE_USER, DELETE_USER, GET_CAMERA, GET_MOTION_MASK,
    GET_MY_KEYS, GET_MY_PASSKEYS, GET_PREFERENCES, GET_SESSION, GET_STORAGE, GET_USER_ACCESS,
    HEALTH, LIST_CAMERAS, LIST_EVENTS, LIST_RECORDINGS, LIST_USERS, LOGOUT, Method, OPS, Op,
    OpKind, PUT_MOTION_MASK, PUT_PREFERENCES, RESET_PASSWORD, SET_EVENT_VERDICT, VERIFY_SESSION,
};
use wardenlens_ui::api::resilience::{SessionClient, SessionLink};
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

/// The page's session: a shared cell holding the real `SessionState`, so the real transitions run.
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

fn boot_body(token: &str) -> String {
    format!(
        r#"{{"user":{{"name":"ann","role":"viewer"}},"csrf_token":"{token}","environment":"production","idle_expires_at_ms":1,"absolute_expires_at_ms":2}}"#
    )
}

fn boot_body_for(user: &str, token: &str) -> String {
    boot_body(token).replace("\"ann\"", &format!("\"{user}\""))
}

fn active(token: &str) -> SessionState {
    SessionState::from_bootstrap(
        serde_json::from_str::<Bootstrap>(&boot_body(token)).map_err(|_| ApiError::Decode),
    )
}

fn cell(token: &str) -> Cell {
    Cell(Rc::new(RefCell::new(active(token))))
}

type Reply = Result<Response, TransportError>;

/// A request index and what runs before it is answered.
type Before = (usize, Box<dyn Fn()>);

/// One row of the table of page operations: the page, the operation, the query it gives.
type Row = (&'static str, &'static Op, Vec<(&'static str, &'static str)>);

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

fn boot(token: &str) -> Reply {
    reply(200, &boot_body(token))
}

const CSRF: &str = r#"{"error":"csrf_failed"}"#;
const CAMERAS: &str = r#"{"cameras":[]}"#;

struct Script {
    replies: RefCell<VecDeque<Reply>>,
    seen: RefCell<Vec<Request>>,
    /// Runs before the n-th request is answered (0-based): a sign-in in another tab.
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

fn token_of(cell: &Cell) -> Option<String> {
    cell.read().and_then(|s| s.csrf_token())
}

/// Every operation a page of the UI calls, with the parameters it gives. Source of truth for the table below; the scan at
/// the end fails when a page names an operation that is not here.
fn page_operations() -> Vec<Row> {
    vec![
        ("live: cameras", &LIST_CAMERAS, vec![]),
        ("live: events", &LIST_EVENTS, vec![("limit", "20")]),
        ("live, settings: preferences", &GET_PREFERENCES, vec![]),
        ("settings: save preferences", &PUT_PREFERENCES, vec![]),
        ("settings: storage", &GET_STORAGE, vec![]),
        ("settings: health", &HEALTH, vec![]),
        ("recent: events", &LIST_EVENTS, vec![("kind", "motion")]),
        ("recent: cameras", &LIST_CAMERAS, vec![]),
        ("recent: not a false alarm", &SET_EVENT_VERDICT, vec![]),
        ("archive: cameras", &LIST_CAMERAS, vec![]),
        (
            "playback / archive: recordings",
            &LIST_RECORDINGS,
            vec![("camera", "c1"), ("limit", "50")],
        ),
        ("event socket re-check: session", &GET_SESSION, vec![]),
        ("logout", &LOGOUT, vec![]),
        ("own password: change", &CHANGE_OWN_PASSWORD, vec![]),
        ("own password: passkeys", &GET_MY_PASSKEYS, vec![]),
        ("own password: keys", &GET_MY_KEYS, vec![]),
        ("users: list", &LIST_USERS, vec![]),
        ("users: add", &ADD_USER, vec![]),
        ("users: check", &VERIFY_SESSION, vec![]),
        ("users: change", &CHANGE_USER, vec![]),
        ("users: delete", &DELETE_USER, vec![]),
        ("users: access", &GET_USER_ACCESS, vec![]),
        ("users: password", &RESET_PASSWORD, vec![]),
        ("filter: name of the camera", &GET_CAMERA, vec![]),
        ("filter: read", &GET_MOTION_MASK, vec![]),
        ("filter: switch", &PUT_MOTION_MASK, vec![]),
    ]
}

/// A value for each parameter of the operation's path.
fn path_of(op: &Op) -> Vec<(&'static str, &'static str)> {
    op.path_params.iter().map(|name| (*name, "1")).collect()
}

/// A 500 answers: one request, no recovery, so the first request is the one under test.
#[test]
fn every_page_operation_carries_the_csrf_header_exactly_once() {
    for (page, op, query) in page_operations() {
        let script = Script::new(vec![reply(500, "{}")]);
        let session = cell("TOKEN-1");
        let client = SessionClient::new(&script, session);
        let _ = block_on(client.call::<serde_json::Value, ()>(op, &path_of(op), &query, None));
        assert_eq!(script.count(), 1, "{page}");
        assert_eq!(script.headers_of(0), vec!["TOKEN-1".to_owned()], "{page}");
    }
}

/// The token is read when the call starts, not when the client is built: one client, a refreshed session between two
/// calls, the second call carries the new token.
#[test]
fn the_token_is_read_when_the_call_starts_not_when_the_client_is_built() {
    let script = Script::new(vec![reply(500, "{}"), reply(500, "{}")]);
    let session = cell("FIRST");
    let client = SessionClient::new(&script, session.clone());
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    *session.0.borrow_mut() = active("SECOND");
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(script.headers_of(0), vec!["FIRST".to_owned()]);
    assert_eq!(script.headers_of(1), vec!["SECOND".to_owned()]);
}

/// No session, no header (the bootstrap and login flows have none either).
#[test]
fn without_a_session_no_header_is_sent() {
    let script = Script::new(vec![reply(500, "{}")]);
    let session = Cell(Rc::new(RefCell::new(SessionState::Anonymous)));
    let client = SessionClient::new(&script, session);
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(script.headers_of(0), Vec::<String>::new());
}

/// `403 csrf_failed` on a GET: the bootstrap once, the same GET once with the new token, the session holds the new token.
#[test]
fn a_get_that_fails_csrf_recovers_with_one_refetch_and_one_repeat() {
    for (page, op, query) in page_operations()
        .into_iter()
        .filter(|(_, op, _)| op.kind == OpKind::Http(Method::Get))
    {
        let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(200, CAMERAS)]);
        let session = cell("OLD");
        let client = SessionClient::new(&script, session.clone());
        let result = block_on(client.get::<serde_json::Value>(op, &path_of(op), &query));
        // A body that does not decode as the operation's type is still a recovered call: the replay was answered 200.
        assert!(
            matches!(result, Ok(_) | Err(ApiError::Decode)),
            "{page}: {result:?}"
        );
        assert_eq!(script.count(), 3, "{page}");
        assert_eq!(script.headers_of(0), vec!["OLD".to_owned()], "{page}");
        assert!(script.url_of(1).ends_with("/api/v1/session"), "{page}");
        assert_eq!(
            script.headers_of(1),
            vec!["OLD".to_owned()],
            "{page}: the bootstrap re-fetch carries the session's token too (ADR 0009 section 4.3)"
        );
        assert_eq!(script.url_of(2), script.url_of(0), "{page}");
        assert_eq!(script.headers_of(2), vec!["NEW".to_owned()], "{page}");
        assert_eq!(token_of(&session).as_deref(), Some("NEW"), "{page}");
    }
}

/// A second `csrf_failed` is returned: no third request to the operation, no second bootstrap, no loop.
#[test]
fn a_repeated_csrf_failure_stops_after_one_retry() {
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("NEW"),
        reply(403, CSRF),
        boot("NEWER"),
        reply(200, CAMERAS),
    ]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Status(403)));
    assert_eq!(
        script.count(),
        3,
        "call, bootstrap, one repeat, and no more"
    );
    assert_eq!(token_of(&session).as_deref(), Some("NEW"));
}

/// An unsafe method keeps its behaviour: the bootstrap is fetched once for the new token, the call is not repeated, the
/// error is returned, the next click uses the new token (ADR 0009 section 3.2).
#[test]
fn an_unsafe_call_is_refetched_but_never_replayed() {
    let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(204, "")]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.call::<(), ()>(&LOGOUT, &[], &[], None));
    assert_eq!(result, Err(ApiError::Status(403)));
    assert_eq!(script.count(), 2);
    assert_eq!(token_of(&session).as_deref(), Some("NEW"));
}

/// The same for a save of the preferences: the values are not sent a second time behind the user's back.
#[test]
fn a_save_of_the_preferences_is_refetched_but_never_replayed() {
    let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(200, "{}")]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let body = serde_json::json!({ "grid_max": 4 });
    let result =
        block_on(client.call::<serde_json::Value, _>(&PUT_PREFERENCES, &[], &[], Some(&body)));
    assert_eq!(result, Err(ApiError::Status(403)));
    assert_eq!(script.count(), 2);
    assert!(script.url_of(1).ends_with("/api/v1/session"));
    assert_eq!(token_of(&session).as_deref(), Some("NEW"));
}

/// Other failures are not recovered.
#[test]
fn a_403_that_is_not_csrf_is_not_recovered() {
    let script = Script::new(vec![reply(403, r#"{"error":"origin_not_allowed"}"#)]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Status(403)));
    assert_eq!(script.count(), 1);
    assert_eq!(token_of(&session).as_deref(), Some("OLD"));
}

/// A `401` during the repeat ends the session through the hook (it is the token the call started with that is still the
/// session's: the refreshed one is adopted only after the repeat).
#[test]
fn a_401_during_the_replay_ends_the_session() {
    let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(401, "{}")]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Unauthenticated));
    assert_eq!(script.count(), 3);
    assert_eq!(*session.0.borrow(), SessionState::Anonymous);
}

/// A `401` of the bootstrap fetch ends the session too.
#[test]
fn a_401_on_the_bootstrap_refetch_ends_the_session() {
    let script = Script::new(vec![reply(403, CSRF), reply(401, "{}")]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Unauthenticated));
    assert_eq!(script.count(), 2);
    assert_eq!(*session.0.borrow(), SessionState::Anonymous);
}

/// A `401` of the first request ends it (and nothing is retried).
#[test]
fn a_401_on_the_first_request_ends_the_session() {
    let script = Script::new(vec![reply(401, "{}")]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Unauthenticated));
    assert_eq!(script.count(), 1);
    assert_eq!(*session.0.borrow(), SessionState::Anonymous);
}

/// The right token: a `401` that answers a call made under the old session, arriving after a newer sign-in, ends nothing
/// (the hook carries the token read when the call started, not the one the session holds when the `401` arrives).
#[test]
fn a_late_401_of_the_replay_does_not_end_a_newer_sign_in() {
    let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(401, "{}")]);
    let session = cell("OLD");
    let other_tab = session.clone();
    // Before the repeat is answered, another sign-in replaces the session.
    *script.before.borrow_mut() = Some((
        2,
        Box::new(move || *other_tab.0.borrow_mut() = active("SIGNED-IN-AGAIN")),
    ));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Unauthenticated));
    assert_eq!(
        *session.0.borrow(),
        active("SIGNED-IN-AGAIN"),
        "a 401 of an old session ended or replaced the new one"
    );
}

/// The same for the first request: a `401` answering a call started under the old token does not end the newer session.
#[test]
fn a_late_401_of_the_first_request_does_not_end_a_newer_sign_in() {
    let script = Script::new(vec![reply(401, "{}")]);
    let session = cell("OLD");
    let other_tab = session.clone();
    *script.before.borrow_mut() = Some((
        0,
        Box::new(move || *other_tab.0.borrow_mut() = active("SIGNED-IN-AGAIN")),
    ));
    let client = SessionClient::new(&script, session.clone());
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(*session.0.borrow(), active("SIGNED-IN-AGAIN"));
}

/// A recording link: the real cell, and a count of the `adopt` calls it got.
#[derive(Clone)]
struct Recording {
    cell: Cell,
    adopted: Rc<RefCell<Vec<Option<String>>>>,
}

impl SessionLink for Recording {
    fn csrf_token(&self) -> Option<String> {
        self.cell.csrf_token()
    }
    fn adopt(&self, captured: Option<&str>, fresh: &Bootstrap) {
        self.adopted.borrow_mut().push(captured.map(str::to_owned));
        self.cell.adopt(captured, fresh);
    }
    fn ended(&self, captured: Option<&str>) {
        self.cell.ended(captured);
    }
}

/// The repeat answers 200 after a newer sign-in: the re-fetched bootstrap is older than that sign-in, so it is not adopted
/// (the state keeps the newer identity, role and token).
#[test]
fn a_repeat_answered_200_after_a_newer_sign_in_keeps_the_newer_sign_in() {
    let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(200, CAMERAS)]);
    let session = cell("OLD");
    let other_tab = session.clone();
    *script.before.borrow_mut() = Some((
        2,
        Box::new(move || *other_tab.0.borrow_mut() = active("SIGNED-IN-AGAIN")),
    ));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(*session.0.borrow(), active("SIGNED-IN-AGAIN"));
}

/// A sibling call that already adopted the same re-fetched bootstrap (the state holds `NEW`, not the `OLD` this call
/// captured): this call does not adopt again, and the state is the same one the adopt would have made.
#[test]
fn a_sibling_that_already_adopted_the_same_bootstrap_leaves_the_state_as_it_is() {
    // The re-fetched bootstrap differs from the sibling's state (another role, same token NEW), so an adopt shows.
    let refetched = boot_body("NEW").replace("viewer", "admin");
    let script = Script::new(vec![
        reply(403, CSRF),
        reply(200, &refetched),
        reply(200, CAMERAS),
    ]);
    let session = cell("OLD");
    let sibling = session.clone();
    *script.before.borrow_mut() =
        Some((2, Box::new(move || *sibling.0.borrow_mut() = active("NEW"))));
    let adopted = Rc::new(RefCell::new(Vec::new()));
    let link = Recording {
        cell: session.clone(),
        adopted: Rc::clone(&adopted),
    };
    let client = SessionClient::new(&script, link);
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        *session.0.borrow(),
        active("NEW"),
        "the sibling's state (viewer) stands; the re-fetched admin bootstrap is not adopted"
    );
}

/// The recovery the adopt exists for: no other sign-in happened, the state still holds the token the call captured, so
/// the re-fetched bootstrap (here another user's, the cookie changed in another tab) is adopted, once, under `OLD`.
#[test]
fn another_tabs_sign_in_is_adopted_while_the_state_still_holds_the_captured_token() {
    let script = Script::new(vec![
        reply(403, CSRF),
        reply(200, &boot_body_for("bob", "BOB")),
        reply(200, CAMERAS),
    ]);
    let session = cell("OLD");
    let adopted = Rc::new(RefCell::new(Vec::new()));
    let link = Recording {
        cell: session.clone(),
        adopted: Rc::clone(&adopted),
    };
    let client = SessionClient::new(&script, link);
    let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(*adopted.borrow(), vec![Some("OLD".to_owned())]);
    assert_eq!(token_of(&session).as_deref(), Some("BOB"));
    assert!(matches!(&*session.0.borrow(), SessionState::Active(i) if i.user == "bob"));
}

/// A `401` on the repeat hands nothing to the session: it ended (or left alone) the session, and the older bootstrap is
/// never adopted, whichever state the session holds when the `401` arrives.
#[test]
fn a_401_on_the_repeat_adopts_nothing() {
    let states: [fn() -> SessionState; 3] = [
        || active("OLD"),
        || active("NEW"),
        || active("SIGNED-IN-AGAIN"),
    ];
    for state in states {
        let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(401, "{}")]);
        // The call captures OLD; the state is what the hook makes it just before the repeat is answered.
        let session = cell("OLD");
        let adopted = Rc::new(RefCell::new(Vec::new()));
        let link = Recording {
            cell: session.clone(),
            adopted: Rc::clone(&adopted),
        };
        let other = session.clone();
        *script.before.borrow_mut() = Some((2, Box::new(move || *other.0.borrow_mut() = state())));
        let client = SessionClient::new(&script, link);
        let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
        assert_eq!(result, Err(ApiError::Unauthenticated));
        assert!(adopted.borrow().is_empty(), "adopted after a 401");
    }
}

/// A `401` on the repeat (sent with `NEW`) ends the session when the state holds `NEW` (a sibling adopted it) or still
/// holds `OLD` (the captured token), and not when it holds a different, newer sign-in. TEST-9: every state it can hold.
#[test]
fn a_401_on_the_repeat_ends_exactly_the_sessions_the_call_was_made_under() {
    for (held, ends) in [("OLD", true), ("NEW", true), ("SIGNED-IN-AGAIN", false)] {
        let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(401, "{}")]);
        let session = cell("OLD");
        let other = session.clone();
        *script.before.borrow_mut() =
            Some((2, Box::new(move || *other.0.borrow_mut() = active(held))));
        let client = SessionClient::new(&script, session.clone());
        let _ = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
        let want = if ends {
            SessionState::Anonymous
        } else {
            active(held)
        };
        assert_eq!(*session.0.borrow(), want, "state held {held}");
    }
}

// ---- `change`: an unsafe call with its code, and the token of a fresh check (#881, #880) -------------------------------

/// A failure is returned with the code and the delay of the answer; nothing is repeated.
#[test]
fn a_change_returns_the_code_and_the_delay_and_is_sent_once() {
    let mut busy = reply(429, r#"{"error":"too_many_attempts"}"#);
    if let Ok(r) = &mut busy {
        r.retry_after = Some("90".to_owned());
    }
    let script = Script::new(vec![busy]);
    let client = SessionClient::new(&script, cell("T"));
    let result = block_on(client.change::<Bootstrap, ()>(&CHANGE_OWN_PASSWORD, &[], None, None));
    let want = CallFailure {
        error: ApiError::Status(429),
        code: Some("too_many_attempts".to_owned()),
        retry_after: Some(90),
    };
    assert_eq!(result, Err(want));
    assert_eq!(script.count(), 1);
    assert_eq!(script.headers_of(0), ["T"]);
}

/// The token of a check goes with the request that has it, once, and with no other.
#[test]
fn the_token_of_a_check_is_sent_only_with_the_change_that_has_it() {
    let fresh = |script: &Script, n: usize| -> Vec<String> {
        let seen = script.seen.borrow();
        let of = seen[n].headers.iter().filter(|(k, _)| *k == FRESH_HEADER);
        of.map(|(_, v)| v.clone()).collect()
    };
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("NEW"),
        reply(500, "{}"),
        reply(500, "{}"),
    ]);
    let client = SessionClient::new(&script, cell("OLD"));
    let token = Some(Secret::new("FRESH".to_owned()));
    let _ = block_on(client.change::<(), ()>(&CHANGE_OWN_PASSWORD, &[], None, token));
    let _ = block_on(client.change::<(), ()>(&CHANGE_OWN_PASSWORD, &[], None, None));
    let _ = block_on(client.call::<(), ()>(&CHANGE_OWN_PASSWORD, &[], &[], None));
    let sent: Vec<_> = (0..4).map(|n| fresh(&script, n)).collect();
    assert_eq!(sent, [vec!["FRESH".to_owned()], vec![], vec![], vec![]]);
}

/// After `csrf_failed` the session is read again and adopted, so that the next try works; the change itself is not repeated.
#[test]
fn a_change_that_fails_csrf_is_not_repeated_and_the_next_one_has_the_new_token() {
    let script = Script::new(vec![reply(403, CSRF), boot("NEW"), reply(500, "{}")]);
    let session = cell("OLD");
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.change::<(), ()>(&CHANGE_OWN_PASSWORD, &[], None, None));
    let code = result.expect_err("refused").code;
    assert_eq!(code.as_deref(), Some("csrf_failed"));
    assert_eq!(
        script.count(),
        2,
        "the change and one question for the session"
    );
    assert_eq!(script.url_of(1), "/api/v1/session");
    assert_eq!(token_of(&session).as_deref(), Some("NEW"));
    let _ = block_on(client.change::<(), ()>(&CHANGE_OWN_PASSWORD, &[], None, None));
    assert_eq!(script.headers_of(2), ["NEW"]);
}

/// A `401` of the change ends the session; any other refusal leaves it and asks nothing.
#[test]
fn a_401_of_a_change_ends_the_session_and_another_refusal_does_not() {
    for (status, body, ends) in [
        (401, "{}", true),
        (403, r#"{"error":"verification_failed"}"#, false),
        (403, r#"{"error":"fresh_check_required"}"#, false),
        (503, "{}", false),
    ] {
        let script = Script::new(vec![reply(status, body)]);
        let session = cell("T");
        let client = SessionClient::new(&script, session.clone());
        let result = block_on(client.change::<(), ()>(&CHANGE_OWN_PASSWORD, &[], None, None));
        assert_eq!(result.expect_err("refused").status(), Some(status));
        assert_eq!(token_of(&session).is_none(), ends, "{status} {body}");
        assert_eq!(script.count(), 1);
    }
}

// ---- the scan: a page cannot name an operation this table does not cover ---------------------------------------------

fn page_source(file: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join(file);
    let text = std::fs::read_to_string(&path).expect("readable page source");
    // Only the code before the first test module: the pages keep their tests in sibling files.
    text.split("#[cfg(test)]").next().unwrap_or("").to_owned()
}

/// The constant of an operation whose name is not its id in capitals.
fn constant_of(id: &str) -> Option<&'static str> {
    match id {
        "my_keys" => Some("GET_MY_KEYS"),
        "my_passkeys" => Some("GET_MY_PASSKEYS"),
        "user_access" => Some("GET_USER_ACCESS"),
        _ => None,
    }
}

/// Every operation constant a page source names is one the table above runs through the entry.
#[test]
fn every_operation_a_page_names_is_in_the_table() {
    let covered: Vec<&str> = page_operations().iter().map(|(_, op, _)| op.id).collect();
    // Operations a page hands to the browser as a URL or a socket (typed `api::urls` functions, media fetches), which
    // carry their own header or none by design, are not API calls of the client.
    let by_url = [
        "live_stream",
        "live_ws",
        "get_clip",
        "get_recap",
        "events_ws",
    ];
    // An operation no page of the scanned sources calls through the client: the login
    // form builds its own client (`LoginPage`, pinned by `api_401_scan.rs`, because a 401 there means wrong
    // credentials). Listed so the scan skips the word, not because they are URLs.
    let not_client_calls = ["login"];
    let mut named = 0;
    for file in [
        "live.rs",
        "recent_page.rs",
        "recorded.rs",
        "archive_view.rs",
        "cameras_page.rs",
        "filter_page.rs",
        "preferences_owner.rs",
        "settings_page.rs",
        "own_password_page.rs",
        "users_page.rs",
        "session.rs",
        "app.rs",
    ] {
        let text = page_source(file);
        for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            let Some(op) = OPS
                .iter()
                .find(|o| o.id.to_uppercase() == word || constant_of(o.id) == Some(word))
            else {
                continue;
            };
            if by_url.contains(&op.id) || not_client_calls.contains(&op.id) {
                continue;
            }
            named += 1;
            assert!(
                covered.contains(&op.id),
                "{file} names `{word}`, which no row of the CSRF table covers"
            );
        }
    }
    assert!(named >= 6, "the scan saw only {named} operation names");
}
