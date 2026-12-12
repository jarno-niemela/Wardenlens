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
use wardenlens_ui::api::ops::{
    GET_PREFERENCES, GET_SESSION, LIST_CAMERAS, LIST_EVENTS, LIST_RECORDINGS, Op,
};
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

// ---- overlapping recoveries --------------------------------------------------------------------------------------------

/// Two GETs of ann's page (`ANN-1`) hit `csrf_failed`. Call X's bootstrap re-fetch is in flight when sibling Y recovers
/// in full: Y's re-fetch reads `ANN-2` and Y adopts it. Then bob signs in in another tab, and X's re-fetch is answered
/// with bob's bootstrap (`BOB`), the cookie's truth; X repeats with `BOB` and gets bob's camera list. X's adopt is
/// refused because the state no longer holds `ANN-1` (Y moved it).
///
/// #666 decision (documented, not a generation counter): the refusal stands. "Newest re-fetch wins" cannot be told from
/// "a newer sign-in must not be overwritten by an older re-fetch" (#542 round 2) without remembering which writer set the
/// state, which is a new field in `SessionInfo` for a window that closes by itself: the page keeps ann/ANN-2 for one call,
/// the server's authorisation is unaffected (it follows the cookie, which is bob's), and the next call that is refused
/// `csrf_failed` (`ANN-2` is not bob's token) re-fetches and adopts bob, which this test pins.
#[test]
fn overlapping_recoveries_keep_the_sibling_adopt_and_the_next_refused_call_heals_it() {
    let session = cell(active("ann", "viewer", "ANN-1"));

    let x = Script::new(vec![
        reply(403, CSRF),
        boot("bob", "admin", "BOB"),
        reply(200, CAMERAS),
    ]);
    let y_session = session.clone();
    let y_requests = Rc::new(RefCell::new(0_usize));
    let y_count = Rc::clone(&y_requests);
    // Before X's re-fetch (request 1) is answered, sibling Y runs to the end.
    *x.before.borrow_mut() = Some((
        1,
        Box::new(move || {
            let y = Script::new(vec![
                reply(403, CSRF),
                boot("ann", "viewer", "ANN-2"),
                reply(200, CAMERAS),
            ]);
            let client = SessionClient::new(&y, y_session.clone());
            let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
            assert!(result.is_ok(), "{result:?}");
            *y_count.borrow_mut() = y.count();
        }),
    ));

    let client = SessionClient::new(&x, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(*y_requests.borrow(), 3, "the sibling recovered in full");
    assert_eq!(x.count(), 3);
    assert_eq!(
        x.headers_of(2),
        vec!["BOB".to_owned()],
        "X's repeat is bob's"
    );
    assert_eq!(
        *session.0.borrow(),
        active("ann", "viewer", "ANN-2"),
        "the documented decision: the sibling's adopt stands for one call"
    );

    // The heal: the next call carries `ANN-2`, the server (bob's cookie) refuses it, and the recovery adopts bob.
    let next = Script::new(vec![
        reply(403, CSRF),
        boot("bob", "admin", "BOB"),
        reply(200, CAMERAS),
    ]);
    let client = SessionClient::new(&next, session.clone());
    let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(next.headers_of(0), vec!["ANN-2".to_owned()]);
    assert_eq!(*session.0.borrow(), active("bob", "admin", "BOB"));
}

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

fn matches_template(template: &str, path: &str) -> bool {
    let t: Vec<&str> = template.split('/').collect();
    let p: Vec<&str> = path.split('/').collect();
    t.len() == p.len()
        && t.iter()
            .zip(&p)
            .all(|(a, b)| (a.starts_with('{') && a.ends_with('}')) || a == b)
}

/// The path a `SessionClient` call of `op` sends, from the transport.
fn path_of(op: &Op, path_params: &[(&str, &str)], query: &[(&str, &str)]) -> String {
    let script = Script::new(vec![reply(500, "{}")]);
    let client = SessionClient::new(&script, cell(active("ann", "viewer", "T")));
    let _ = block_on(client.get::<serde_json::Value>(op, path_params, query));
    let url = script.seen.borrow()[0].url.clone();
    url.split('?').next().unwrap_or_default().to_owned()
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

/// ADR 0009 section 4.3: the server checks the CSRF header only on unsafe methods and on the media `GET`s, so only those
/// `GET`s can be answered `403 csrf_failed` after `wardenlens auth rotate-csrf-key`. The ticket's recovery ("a
/// `403 csrf_failed` GET re-fetches once and repeats once") is useful only on a GET that can be refused that way. Every
/// GET the pages send through `SessionClient` is a `Csrf::Never` route, so against the real server the recovery never
/// runs (the e2e row arms a `csrf_failed` on `/api/v1/cameras` by a test switch, which the real route never answers), while
/// every GET that can be refused (`clip`, `recap`, `live`, `recordings/{id}/file`) is a raw fetch in `recorded.rs` /
/// `player.rs` with no `csrf_failed` handling: after a key rotation every clip, recap and live HTTP tile fails for good,
/// and nothing ever re-fetches the bootstrap (the JSON GETs keep succeeding, so no call adopts the new token).
#[test]
fn every_get_the_server_can_refuse_csrf_failed_is_recovered_by_the_ui() {
    let required = csrf_required_get_routes();
    let page_gets: Vec<String> = [
        (&LIST_CAMERAS, vec![]),
        (&LIST_EVENTS, vec![("limit", "20")]),
        (&GET_PREFERENCES, vec![]),
        (&LIST_RECORDINGS, vec![("camera", "c1")]),
        (&GET_SESSION, vec![]),
    ]
    .iter()
    .map(|(op, q)| path_of(op, &[], q))
    .collect();
    let reachable: Vec<&String> = page_gets
        .iter()
        .filter(|p| required.iter().any(|t| matches_template(t, p)))
        .collect();

    // The media fetchers of the UI: a csrf_failed recovery shows as a use of the session entry or of the decision.
    let mut unrecovered = Vec::new();
    for file in ["recorded.rs", "player.rs"] {
        let src = workspace_file(&format!("crates/wardenlens-ui/src/{file}"));
        // #666: a fetcher recovers when it asks the shared decision (`media_csrf_stale`) and runs the shared recovery
        // (`SessionClient::recover_csrf`); a word in a comment is not enough, so both calls are matched.
        let recovers = src.contains("media_csrf_stale(") && src.contains(".recover_csrf(");
        if src.contains("fetch_with_str_and_init") && !recovers {
            unrecovered.push(file);
        }
    }
    assert!(
        unrecovered.is_empty(),
        "GET routes the server refuses `403 csrf_failed` ({required:?}) are fetched in {unrecovered:?} with no recovery; \
         the GETs that do recover ({page_gets:?}) can be refused csrf_failed on none of their paths ({reachable:?})"
    );
}
