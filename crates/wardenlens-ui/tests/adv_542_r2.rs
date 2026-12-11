//! #542 round 2 adversary: `SessionClient` against overlapping recoveries, and the reach of the `csrf_failed` recovery
//! against the server's own route table. Public API only; a scripted transport answers each request and may run a whole
//! second call (a sibling on the same page) or change the session just before it answers.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::indexing_slicing,
    clippy::expect_used,
    clippy::panic,
    clippy::unnecessary_wraps,
    reason = "test code: a failing helper must fail the test loudly"
)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Request, Response, Transport, TransportError,
};
use wardenlens_ui::api::ops::LIST_CAMERAS;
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

type Before = (usize, Box<dyn Fn()>);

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
            .filter(|(k, _)| *k == CSRF_HEADER)
            .map(|(_, v)| v.clone())
            .collect()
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

// ---- recoveries --------------------------------------------------------------------------------------------

/// A sibling adopted `NEW`; this call (started under `OLD`) is repeated with `NEW` and answered `401`; meanwhile the user
/// signed out and signed in again as the same user (token `ANN-3`). The `[OLD, NEW]` hook must leave `ANN-3` alone.
#[test]
fn a_repeat_401_leaves_a_sign_in_of_the_same_user_with_a_third_token_alone() {
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("ann", "viewer", "NEW"),
        reply(401, "{}"),
    ]);
    let session = cell(active("ann", "viewer", "OLD"));
    let tab = session.clone();
    *script.before.borrow_mut() = Some((
        2,
        Box::new(move || *tab.0.borrow_mut() = active("ann", "viewer", "ANN-3")),
    ));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Unauthenticated));
    assert_eq!(*session.0.borrow(), active("ann", "viewer", "ANN-3"));
}

/// The re-fetch hands back the very token the call sent (the `csrf_failed` was not a stale token, for example a
/// `Sec-Fetch-Site` refusal): the repeat fails the same way and nothing loops. Three requests, the second error returned.
#[test]
fn a_refetch_that_returns_the_same_token_is_repeated_once_and_stops() {
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("ann", "viewer", "SAME"),
        reply(403, CSRF),
        reply(200, CAMERAS),
    ]);
    let session = cell(active("ann", "viewer", "SAME"));
    let client = SessionClient::new(&script, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert_eq!(result, Err(ApiError::Status(403)));
    assert_eq!(script.count(), 3);
    for n in 0..3 {
        assert_eq!(script.headers_of(n), vec!["SAME".to_owned()], "request {n}");
    }
    assert_eq!(*session.0.borrow(), active("ann", "viewer", "SAME"));
}

/// The owner of the state is gone (`read` is `None`): no header, and a `csrf_failed` recovery hands nothing to anyone and
/// does not panic.
#[test]
fn a_call_after_the_page_is_gone_sends_no_header_and_adopts_nothing() {
    #[derive(Clone)]
    struct Gone(Rc<RefCell<usize>>);
    impl StateCell for Gone {
        fn read(&self) -> Option<SessionState> {
            None
        }
        fn modify(&self, _change: impl FnOnce(&SessionState) -> SessionState) {
            *self.0.borrow_mut() += 1;
        }
    }
    let script = Script::new(vec![
        reply(403, CSRF),
        boot("ann", "viewer", "NEW"),
        reply(200, CAMERAS),
    ]);
    let gone = Gone(Rc::new(RefCell::new(0)));
    let client = SessionClient::new(&script, gone.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert!(result.is_ok());
    assert_eq!(script.headers_of(0), Vec::<String>::new());
    assert!(
        script.headers_of(1).is_empty(),
        "the re-fetch has no token to send"
    );
    assert_eq!(script.headers_of(2), vec!["NEW".to_owned()]);
}

// ---- the reach of the recovery against the server's route table -------------------------------------------------------

fn workspace_file(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The `GET` path templates the server answers `403 csrf_failed` on a missing or wrong token (`Csrf::Always`), read from
/// `wardenlens-api`'s route table: explicit `row(Method::GET, "...", _, Csrf::Always)` rows and every `stream_row("...")`.
fn csrf_required_get_routes() -> Vec<String> {
    let text: String = workspace_file("crates/wardenlens-api/src/access.rs")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let start = text.find("pub(crate)constROUTES").expect("ROUTES");
    let table = &text[start..];
    let table = &table[..table.find("];").expect("end of ROUTES")];
    let mut out = Vec::new();
    for piece in table.split("row(").skip(1) {
        let quoted = piece.split('"').nth(1).unwrap_or_default();
        let is_stream = table.contains(&format!("stream_row(\"{quoted}\")"))
            && !table.contains(&format!("ws_stream_row(\"{quoted}\")"));
        let is_get_always = piece.starts_with("Method::GET,") && {
            let end = piece.find(')').unwrap_or(piece.len());
            piece[..end].contains("Csrf::Always")
        };
        if is_stream || is_get_always {
            out.push(quoted.to_owned());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Sanity of the parser: the media routes of ADR 0009 section 4.3 are found.
#[test]
fn the_route_table_parser_finds_the_media_gets() {
    let routes = csrf_required_get_routes();
    for want in [
        "/api/v1/cameras/{id}/clip",
        "/api/v1/cameras/{id}/recap",
        "/api/v1/cameras/{id}/live",
        "/api/v1/recordings/{id}/file",
    ] {
        assert!(routes.iter().any(|r| r == want), "{want} in {routes:?}");
    }
    assert!(!routes.iter().any(|r| r == "/api/v1/cameras"), "{routes:?}");
}
