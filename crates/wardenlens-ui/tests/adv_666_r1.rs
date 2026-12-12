//! #666 round 1 adversary: the media `csrf_failed` recovery (`SessionClient::recover_csrf`) against overlapping recoveries,
//! repeated tokens and late `401`s, and the wasm-only tile loop (`player.rs::session_loop`) read as text where no native
//! test can run it. Public API only, plus this crate's own source text.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::indexing_slicing,
    clippy::expect_used,
    clippy::panic,
    clippy::string_slice,
    clippy::arithmetic_side_effects,
    clippy::unnecessary_wraps,
    reason = "test code: a failing helper must fail the test loudly"
)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Request, Response, Transport, TransportError,
};
use wardenlens_ui::api::ops::LIST_CAMERAS;
use wardenlens_ui::api::resilience::{Recovery, SessionClient};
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

// ---- recover_csrf, natively -------------------------------------------------------------------------------------

/// The re-fetch answers the very token the refused request carried (the key was not rotated after all, or the server
/// is confused): the recovery is still one request, hands that token back for the one repeat, and changes nothing.
#[test]
fn a_refetch_that_returns_the_same_token_is_one_request_and_changes_nothing() {
    let script = Script::new(vec![boot("ann", "viewer", "OLD")]);
    let session = cell(active("ann", "viewer", "OLD"));
    let client = SessionClient::new(&script, session.clone());
    assert_eq!(
        block_on(client.recover_csrf(Some("OLD"))),
        Recovery::Fresh(Secret::new("OLD".to_owned()))
    );
    assert_eq!(script.count(), 1);
    assert_eq!(*session.0.borrow(), active("ann", "viewer", "OLD"));
}

/// A media request made while nobody was signed in (`captured` = `None`) whose re-fetch is answered `401` after the user
/// has signed in meanwhile: the new sign-in is not ended by the old request.
#[test]
fn a_401_on_the_refetch_of_a_signed_out_request_leaves_a_later_sign_in_alone() {
    let script = Script::new(vec![reply(401, "{}")]);
    let session = cell(active("ann", "viewer", "ANN"));
    let client = SessionClient::new(&script, session.clone());
    assert_eq!(block_on(client.recover_csrf(None)), Recovery::SessionEnded);
    assert_eq!(*session.0.borrow(), active("ann", "viewer", "ANN"));
}

/// A `401` that lands on the re-fetch after a sibling recovery already adopted the new token: the request was made under
/// `OLD`, so the page (now `NEW`) is not ended by it (#542's residual, unchanged by #666).
#[test]
fn a_401_on_the_refetch_after_a_sibling_adopted_ends_nothing() {
    let script = Script::new(vec![reply(401, "{}")]);
    let session = cell(active("ann", "viewer", "OLD"));
    let tab = session.clone();
    *script.before.borrow_mut() = Some((
        0,
        Box::new(move || *tab.0.borrow_mut() = active("ann", "viewer", "NEW")),
    ));
    let client = SessionClient::new(&script, session.clone());
    assert_eq!(
        block_on(client.recover_csrf(Some("OLD"))),
        Recovery::SessionEnded
    );
    assert_eq!(*session.0.borrow(), active("ann", "viewer", "NEW"));
}

/// Refusals of the re-fetch that are not a `401` (origin, throttling with a `Retry-After`, an empty body): one request,
/// no wait, the session untouched, `Failed`.
#[test]
fn other_refusals_of_the_refetch_are_failed_without_a_wait_or_a_retry() {
    let throttled = Ok(Response {
        status: 429,
        body: br#"{"error":"rate_limited"}"#.to_vec(),
        retry_after: Some("1".to_owned()),
    });
    for failure in [
        reply(403, r#"{"error":"origin_not_allowed"}"#),
        throttled,
        reply(200, ""),
        reply(200, r#"{"user":null}"#),
    ] {
        let script = Script::new(vec![failure, boot("ann", "viewer", "NEW")]);
        let session = cell(active("ann", "viewer", "OLD"));
        let client = SessionClient::new(&script, session.clone());
        assert_eq!(block_on(client.recover_csrf(Some("OLD"))), Recovery::Failed);
        assert_eq!(script.count(), 1, "no second request");
        assert_eq!(*session.0.borrow(), active("ann", "viewer", "OLD"));
    }
}

/// The overlap of the ticket, seen from a **media** recovery: tile X's connection was opened under `ANN-1`; while X's
/// re-fetch is in flight a sibling JSON call recovers in full and adopts `ANN-2`; bob signs in in another tab, so X's
/// re-fetch is answered with bob's bootstrap. The adopt is refused (the documented decision), and `recover_csrf` hands
/// back `BOB`, the cookie's token. The page's token is `ANN-2`, which bob's cookie refuses: a fetcher that repeats with
/// the page's token instead of `Recovery::Fresh`'s is refused `csrf_failed` again. This pins the premise of the
/// `recover_tile_token` finding below.
#[test]
fn after_a_refused_adopt_the_page_token_is_not_the_token_the_server_accepts() {
    let session = cell(active("ann", "viewer", "ANN-1"));
    let x = Script::new(vec![boot("bob", "admin", "BOB")]);
    let y_session = session.clone();
    *x.before.borrow_mut() = Some((
        0,
        Box::new(move || {
            let y = Script::new(vec![
                reply(403, CSRF),
                boot("ann", "viewer", "ANN-2"),
                reply(200, CAMERAS),
            ]);
            let client = SessionClient::new(&y, y_session.clone());
            let result = block_on(client.get::<serde_json::Value>(&LIST_CAMERAS, &[], &[]));
            assert!(result.is_ok(), "{result:?}");
        }),
    ));
    let client = SessionClient::new(&x, session.clone());
    let fresh = block_on(client.recover_csrf(Some("ANN-1")));
    assert_eq!(fresh, Recovery::Fresh(Secret::new("BOB".to_owned())));
    assert_eq!(x.headers_of(0), vec!["ANN-1".to_owned()]);
    let page_token = session.0.borrow().csrf_token();
    assert_eq!(page_token.as_deref(), Some("ANN-2"));
    assert_ne!(
        page_token.as_deref(),
        Some("BOB"),
        "the page token differs from the one the cookie accepts"
    );
}

// ---- the tile loop, as text (wasm only) --------------------------------------------------------------------------

fn source(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name);
    std::fs::read_to_string(&path).expect("a source file of this crate")
}

fn squashed_code(src: &str) -> String {
    src.lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn function(text: &str, name: &str) -> String {
    let start = text
        .find(&format!("fn{name}("))
        .unwrap_or_else(|| panic!("fn {name} exists"));
    let open = start + text[start..].find('{').expect("a body");
    let mut depth = 0_usize;
    for (i, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return text[start..=open + i].to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("fn {name} has no end");
}

/// ADR 0009 section 4.3 as amended by this PR: a media `GET` (live HTTP included) recovers with "one repeat with the
/// re-fetched token". `recorded.rs::fetch_media` repeats with `Recovery::Fresh`'s token; the tile throws it away
/// (`matches!(recovery, Recovery::Fresh(_))`) and its next connection re-reads `session_token(inner.session)`, which
/// after a refused adopt (see `after_a_refused_adopt_the_page_token_is_not_the_token_the_server_accepts`) is a token the
/// server refuses. The second `csrf_failed` is final (`recovered`), so the tile is `Failed` for good where the clip
/// player, in the same situation, plays. The tile must carry the re-fetched token into its repeat.
#[test]
fn the_tile_repeat_carries_the_refetched_token_not_the_page_token() {
    let code = squashed_code(&source("player.rs"));
    let recover = function(&code, "recover_tile_token");
    assert!(
        !recover.contains("Recovery::Fresh(_)"),
        "recover_tile_token discards the re-fetched token: {recover}"
    );
}

/// Every other await in `session_loop` is followed by `if !inner.current(generation) { return; }` before the loop
/// touches the tile's shared state: a `stop` (the tile scrolled out of view, the page hidden) or a newer `start` owns
/// `Inner::status` now. The new await (`recover_tile_token`) is not: when the stream is stopped or restarted while the
/// re-fetch is in flight, `recover_tile_token` returns `false` and the stale loop writes `Status::Failed` over the
/// `Stopped` that `stop` set (or over the newer generation's `Connecting`/`Playing`), so `data-stream-state` reads
/// `failed` on a tile that did not fail.
#[test]
fn a_stale_tile_loop_does_not_mark_a_stopped_or_restarted_tile_failed_after_the_refetch() {
    let code = squashed_code(&source("player.rs"));
    // #672: the recovery moved into `csrf_step` (the loop was over the lint's length), whose call is `let fresh = ...await;`,
    // and the check follows it at once.
    let looped = function(&code, "csrf_step");
    let after = "recover_tile_token(inner,opened_under).await};";
    let at = looped
        .find(after)
        .expect("the recovery call of the CsrfStale step");
    let rest = &looped[at + after.len()..];
    assert!(
        rest.starts_with("if!inner.current(generation){returnNone;}"),
        "after the re-fetch the stale loop sets the shared status without checking its generation: {}",
        &rest[..rest.len().min(80)]
    );
}
