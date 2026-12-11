//! #653 round 3 adversary: argument and value mutants of the event socket's identity wiring that every other test in the
//! crate lets through (checked by applying each mutant to the source and running `cargo test -p wardenlens-ui --tests`).
//!
//! `EventLink` is wasm only, so these pin its source (whitespace removed, as `event_link_wiring.rs` and `adv_653_r2.rs`
//! do). Each test names the mutant it kills and what the mutant breaks in the browser.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    reason = "test code: a missing source file must fail the test loudly"
)]

use std::fs;
use std::path::Path;

fn source(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name);
    fs::read_to_string(&path).expect("a source file of this crate")
}

/// Whitespace-free text, so a pin does not depend on rustfmt's line breaks.
fn squash(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The squashed text of `fn name` up to the next doc comment at method indentation (or, for a free function, at column 0).
fn body(src: &str, name: &str) -> String {
    let start = src
        .find(&format!("fn {name}("))
        .expect("the function exists");
    let rest = &src[start..];
    let tail = rest.get(1..).unwrap_or("");
    let next = [
        tail.find("\n    /// "),
        tail.find("\n/// "),
        tail.find("\nfn "),
    ]
    .into_iter()
    .flatten()
    .min();
    squash(
        next.and_then(|i| rest.get(..i.saturating_add(1)))
            .unwrap_or(rest),
    )
}

/// The squashed argument list of the page's `EventLink::new(...)` call, up to its closing parenthesis, with line comments
/// removed (so a needle cannot be satisfied by a comment).
fn event_link_args(page: &str) -> String {
    let code: String = source(page)
        .lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let text = squash(&code);
    let at = text
        .find("EventLink::new(")
        .expect("the page builds an EventLink");
    let args = &text[at.saturating_add("EventLink::new(".len())..];
    let mut depth = 0_i32;
    for (i, c) in args.char_indices() {
        match c {
            '(' | '{' | '[' => depth = depth.saturating_add(1),
            ')' | '}' | ']' if depth == 0 => return args[..i].to_owned(),
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    args.to_owned()
}

/// Mutant: `move |_opened_under| end_session_from(session, None)` in `live.rs` (or `end_session_from(ctx.session, None)` in
/// `recent_page.rs`'s `end_session_on_revoke`). `after_unauthenticated_from(None)` keeps an active session, so a genuine
/// revoke (a `4401` under the page's own token) stops the link and shows "signed out" while the session stays `Active`:
/// no login prompt, the W2b defect #653 was filed for, through the other argument.
#[test]
fn adv653r3_both_pages_end_the_session_the_revoked_connection_was_opened_under() {
    let live = event_link_args("live.rs");
    assert!(
        live.contains(",move|opened_under|end_session_from(session,opened_under),"),
        "live.rs: on_signed_out must hand the revoked connection's token to end_session_from: {live}"
    );
    let recent = event_link_args("recent_page.rs");
    assert!(
        recent.contains(",move|opened_under|end_session_on_revoke(ctx,opened_under),"),
        "recent_page.rs: on_signed_out must hand the revoked connection's token on: {recent}"
    );
    let end = body(&source("recent_page.rs"), "end_session_on_revoke");
    assert!(
        end.contains("{end_session_from(ctx.session,captured);}"),
        "recent_page.rs: end_session_on_revoke must pass `captured` on: {end}"
    );
    let session = body(&source("session.rs"), "end_session_from");
    assert!(
        session.contains("state.after_unauthenticated_from(captured)"),
        "session.rs: end_session_from must decide on `captured`: {session}"
    );
}

/// Mutant: `on_recheck(Recheck::Active)` in `on_rechecked` (the answer is dropped). Every re-check then reconnects: a failed
/// one reopens a socket a revoked session's upgrade refuses (the round-2 "connecting for ever"), and a `401` reopens a
/// socket under no token.
#[test]
fn adv653r3_on_rechecked_hands_identity_the_answer_it_got() {
    let link = source("event_link.rs");
    let rechecked = body(&link, "on_rechecked");
    assert!(
        rechecked.contains("letrecovery=self.identity.borrow_mut().on_recheck(result);"),
        "on_rechecked must pass the re-check's answer to Identity::on_recheck: {rechecked}"
    );
    assert!(
        rechecked.starts_with("fnon_rechecked(self:&Rc<Self>,result:Recheck)"),
        "{rechecked}"
    );
}

/// Mutant: `let answered = Rc::new(Cell::new(false));` in `run_recheck` (the answer and the timeout no longer share the
/// settled flag). Both then answer: an `Active` re-check reopens the socket, and ten seconds later the timeout's `Failed`
/// takes the backoff and re-checks again over the open socket (`rechecking` is set, so that socket's `4401` is `Wait` and
/// is ignored), then reopens a healthy socket on the second `Active`.
#[test]
fn adv653r3_the_recheck_and_its_timeout_share_one_settled_flag() {
    let run = body(&source("event_link.rs"), "run_recheck");
    assert_eq!(
        run.matches("Rc::new(Cell::new(").count(),
        1,
        "one flag only: {run}"
    );
    for needle in [
        "letsettled=Rc::new(Cell::new(false));",
        "letanswered=Rc::clone(&settled);",
    ] {
        assert!(run.contains(needle), "run_recheck: {needle}: {run}");
    }
    let flag = run.find("letsettled=").expect("the flag");
    let shared = run
        .find("letanswered=Rc::clone(&settled);")
        .expect("shared");
    let first_spawn = run.find("spawn_local(").expect("a task");
    assert!(flag < shared && shared < first_spawn, "{run}");
}

/// Mutant: `const RECHECK_TIMEOUT_MS: i32 = 0;` (or any other value). ADR 0007 section 9 fixes the re-check timeout at 10 s; a
/// zero timeout makes every re-check `Failed`, so the page never recovers from a stale `4401` (it re-checks for ever on the
/// backoff and never reconnects).
#[test]
fn adv653r3_the_recheck_timeout_is_the_adrs_ten_seconds() {
    let link = squash(&source("event_link.rs"));
    assert!(
        link.contains("constRECHECK_TIMEOUT_MS:i32=10_000;"),
        "RECHECK_TIMEOUT_MS must be ADR 0007's 10 s"
    );
    let adr = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/adr/0007-event-model-and-engine.md"),
    )
    .expect("ADR 0007");
    assert!(
        squash(&adr).contains("failedortimed-out(10s)re-check"),
        "the ADR's figure moved: update both"
    );
}

/// Mutant: `if !settled.replace(true) && false { link.on_rechecked(Recheck::Failed); }` (or any other guard that never lets
/// the timeout answer). `event_link_wiring.rs` checks that the strings `!settled.replace(true)` and
/// `link.on_rechecked(Recheck::Failed)` occur, not that the one guards the other, so the timeout can be switched off and a
/// `GET_SESSION` that never answers leaves the page "connecting" for ever again (round 2's finding).
#[test]
fn adv653r3_the_timeout_answers_failed_whenever_it_settles_first() {
    let run = body(&source("event_link.rs"), "run_recheck");
    assert!(
        run.contains(
            "sleep_ms(RECHECK_TIMEOUT_MS).await;if!settled.replace(true){link.on_rechecked(Recheck::Failed);}"
        ),
        "the timeout's guard is exactly the shared flag: {run}"
    );
    assert!(
        run.contains("letresult=(answer.recheck)().await;if!answered.replace(true){answer.on_rechecked(result);}"),
        "the answer's guard is exactly the shared flag: {run}"
    );
}

/// Mutant: `recheck_session` returns `Recheck::Active` whatever the bootstrap answered. A failed re-check (a `5xx`, a
/// transport error, a timeout of the request itself) then reopens the socket at once, which a revoked session's upgrade
/// refuses (`401`, seen as 1006): "connecting" for ever, the round-2 finding `Recovery::Backoff` was changed for.
#[test]
fn adv653r3_the_recheck_reports_what_the_bootstrap_answered() {
    let recheck = body(&source("session.rs"), "recheck_session");
    let fetch = recheck
        .find("letresult=authed_client(session).get::<Bootstrap>(&crate::api::ops::GET_SESSION,&[],&[]).await;")
        .expect("the re-check fetches the bootstrap through the hooked client");
    let verdict = recheck
        .find("crate::event_stream::Recheck::from_result(&result)}")
        .expect("and classifies that result");
    assert!(fetch < verdict, "{recheck}");
}
