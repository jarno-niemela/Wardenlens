//! The two bounded recoveries of the API client (task #476; ADR 0009 sections 3.2 and 6.3, #447, ADR 0010 section 7).
//!
//! * **The session bootstrap and a `503`.** The stand-in of #447 (the cookie routes answer `503 unavailable` because
//!   the CSRF key could not be loaded) carries **no** `Retry-After` and is permanent until the operator repairs it:
//!   it is never retried. A transient `503` carries `Retry-After: 5`: it is retried **once**, after the delay
//!   capped at [`MAX_RETRY_AFTER_SECS`]. A second `503` is final.
//! * **`403 csrf_failed`.** The token of the session no longer matches (the key was rotated): the bootstrap is
//!   fetched **once** for the new token. A `GET` is then repeated **once** with it. An unsafe request is **not**
//!   replayed (ADR 0009 section 3.2: "it shows an error, it does not replay an unsafe request"); the new token is
//!   handed back so the next click works. `403 origin_not_allowed` never refetches: a fresh token cannot change
//!   the origin of the page.
//!
//!   The media `GET`s (`clip`, `recap`, live HTTP) are the only `GET`s the server refuses that way; the page fetches them raw,
//!   so they recover through [`media_csrf_stale`] (the decision) and [`SessionClient::recover_csrf`] (the one re-fetch, shared
//!   with the JSON loop), and the fetcher repeats its request once itself (#666).
//!
//! The decisions are pure ([`bootstrap_next`], [`csrf_next`]) and the loops are generic over [`Transport`] and
//! [`Sleeper`], so the native tests run exactly the code the browser runs; `web::FetchTransport` and
//! `web::BrowserSleeper` are the only browser parts.

use std::future::Future;

use serde::{Serialize, de::DeserializeOwned};

use super::client::{ApiError, CallFailure, Client, Transport};
use super::ops::{GET_SESSION, Method, Op, OpKind};
use super::types::{Bootstrap, Secret};

/// The longest `Retry-After` the page waits, seconds. A longer delay (or a hostile one) is waited at this length.
pub const MAX_RETRY_AFTER_SECS: u32 = 10;

/// The error code of `403` for a missing or wrong CSRF token (ADR 0009 section 6.3).
pub const CODE_CSRF_FAILED: &str = "csrf_failed";

/// Waits a number of seconds. A trait so the native tests wait on nothing (TEST-5).
pub trait Sleeper {
    /// Completes after `secs` seconds.
    fn sleep(&self, secs: u32) -> impl Future<Output = ()>;
}

/// What to do after the first answer to the session bootstrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapNext {
    /// The failure is final.
    Stop,
    /// A transient `503`: wait this many seconds (already capped) and ask once more.
    WaitThenRetry(u32),
}

/// The decision for the failure of the first bootstrap request. `503` with a `Retry-After` is retried after the
/// capped delay; `503` without one is the permanent stand-in (#447) and stops; every other failure stops.
pub fn bootstrap_next(failure: &CallFailure) -> BootstrapNext {
    match (&failure.error, failure.retry_after) {
        (ApiError::Status(503), Some(secs)) => {
            BootstrapNext::WaitThenRetry(secs.min(MAX_RETRY_AFTER_SECS))
        }
        _ => BootstrapNext::Stop,
    }
}

/// Reads the session bootstrap: one request, and one more after a transient `503` (see [`bootstrap_next`]).
///
/// # Errors
///
/// The [`ApiError`] of the last request.
pub async fn fetch_bootstrap<T: Transport + Clone, S: Sleeper>(
    transport: &T,
    sleeper: &S,
) -> Result<Bootstrap, ApiError> {
    let client = Client::new(transport.clone());
    match client
        .call_detailed::<Bootstrap, ()>(&GET_SESSION, &[], &[], None)
        .await
    {
        Ok(boot) => Ok(boot),
        Err(failure) => match bootstrap_next(&failure) {
            BootstrapNext::Stop => Err(failure.error),
            BootstrapNext::WaitThenRetry(secs) => {
                sleeper.sleep(secs).await;
                client.get::<Bootstrap>(&GET_SESSION, &[], &[]).await
            }
        },
    }
}

/// What to do after a failure of a call with a CSRF token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsrfNext {
    /// Not a CSRF failure (any other status, `origin_not_allowed`, a plain `403`, no code at all).
    No,
    /// `403 csrf_failed` on a safe method: fetch the bootstrap once, then repeat the call once with the new token.
    RefetchAndReplay,
    /// `403 csrf_failed` on an unsafe method: fetch the bootstrap once for the new token; the call is not repeated.
    RefetchOnly,
}

/// The decision for the failure of a call made with method `method`.
pub fn csrf_next(method: Method, failure: &CallFailure) -> CsrfNext {
    if failure.error == ApiError::Status(403) && failure.code.as_deref() == Some(CODE_CSRF_FAILED) {
        if method == Method::Get {
            CsrfNext::RefetchAndReplay
        } else {
            CsrfNext::RefetchOnly
        }
    } else {
        CsrfNext::No
    }
}

/// Whether a refused media `GET` (`clip`, `recap`, `live` over HTTP: the only `GET`s the server checks the CSRF header on,
/// ADR 0009 section 4.3) failed because the session's token is stale: `403 csrf_failed`, the same decision [`csrf_next`]
/// makes for a `GET` of [`SessionClient`]. Every other answer, `origin_not_allowed` and `transport_not_allowed` included,
/// is not (#666). The raw fetchers read the status and the `code` of the refusal and ask this once per request.
pub fn media_csrf_stale(status: u16, code: Option<&str>) -> bool {
    let failure = CallFailure {
        error: ApiError::Status(status),
        code: code.map(str::to_owned),
        retry_after: None,
    };
    csrf_next(Method::Get, &failure) == CsrfNext::RefetchAndReplay
}

/// The result of the shared loop ([`refresh_core`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refreshed<R, E> {
    /// The result of the call (of its repeat, when there was one).
    pub result: Result<R, E>,
    /// The bootstrap fetched after a `csrf_failed`: the session's truth now (the cookie may belong to another user
    /// after a sign-in in another tab), so the caller rebuilds its state from all of it, not from the token alone
    /// (`SessionState::after_refresh`). Its token is a `Secret`, so `Debug` never prints it.
    pub refetched: Option<Bootstrap>,
}

#[cfg(test)]
impl<R, E> Refreshed<R, E> {
    /// The CSRF token of [`Refreshed::refetched`].
    pub(crate) fn new_csrf(&self) -> Option<&str> {
        self.refetched.as_ref().map(|b| b.csrf_token.expose())
    }
}

/// Calls `op` with `csrf`. On `403 csrf_failed` fetches the bootstrap once; a `GET` is repeated once with the new
/// token, an unsafe method is not (the first error is returned with the new token). If that fetch fails with `401`
/// the result is `Unauthenticated` (the session is gone); with anything else the first error stands.
///
/// This variant ends nothing on a `401` and hands nothing to a session; pages use [`SessionClient`], which does (#542).
/// It has no production caller, so it exists for this module's own tests of the shared loop (`cfg(test)`, #666: the #476
/// regression suites moved onto `SessionClient`; `tests/api_401_scan.rs` still guards the word).
#[cfg(test)]
pub(crate) async fn call_with_csrf_refresh<
    T: Transport + Clone,
    R: DeserializeOwned,
    B: Serialize,
>(
    transport: &T,
    csrf: &str,
    op: &Op,
    path_params: &[(&str, &str)],
    query: &[(&str, &str)],
    body: Option<&B>,
) -> Refreshed<R, ApiError> {
    let refreshed = refresh_core(transport, Some(csrf), None, op, path_params, query, body).await;
    Refreshed {
        result: refreshed.result.map_err(|failure| failure.error),
        refetched: refreshed.refetched,
    }
}

/// What a `401` runs: the session of the page ends if it is still the one holding the given token (#640).
type Hook = std::rc::Rc<dyn Fn(Option<&str>)>;

/// A client that sends `csrf` (when there is one) and, on a `401`, runs `hook` once for each identity in `ends`: the
/// tokens of the sessions the request may have been made under.
fn client_with<T: Transport>(
    transport: T,
    csrf: Option<&str>,
    hook: Option<&Hook>,
    ends: Vec<Option<String>>,
) -> Client<T> {
    let mut client = Client::new(transport);
    if let Some(token) = csrf {
        client = client.with_csrf(token.to_owned());
    }
    if let Some(hook) = hook {
        let hook = std::rc::Rc::clone(hook);
        client = client.with_unauthenticated(move || {
            for identity in &ends {
                hook(identity.as_deref());
            }
        });
    }
    client
}

/// The one bootstrap re-fetch of a `csrf_failed` recovery, shared by [`refresh_core`] (JSON calls) and
/// [`SessionClient::recover_csrf`] (the raw media fetchers, #666): it carries the token the refused request carried (ADR
/// 0009 section 4.3), and a `401` of it runs `hook` for that token's session.
async fn refetch_session<T: Transport + Clone>(
    transport: &T,
    csrf: Option<&str>,
    hook: Option<&Hook>,
) -> Result<Bootstrap, ApiError> {
    client_with(transport.clone(), csrf, hook, vec![csrf.map(str::to_owned)])
        .get::<Bootstrap>(&GET_SESSION, &[], &[])
        .await
}

/// The shared loop, with the token optional (no session: no header) and a hook that every `401` of the call, of
/// the bootstrap fetch and of the repeat runs.
async fn refresh_core<T: Transport + Clone, R: DeserializeOwned, B: Serialize>(
    transport: &T,
    csrf: Option<&str>,
    hook: Option<&Hook>,
    op: &Op,
    path_params: &[(&str, &str)],
    query: &[(&str, &str)],
    body: Option<&B>,
) -> Refreshed<R, CallFailure> {
    let captured = csrf.map(str::to_owned);
    let client = client_with(transport.clone(), csrf, hook, vec![captured.clone()]);
    let failure = match client.call_detailed(op, path_params, query, body).await {
        Ok(value) => {
            return Refreshed {
                result: Ok(value),
                refetched: None,
            };
        }
        Err(failure) => failure,
    };
    let OpKind::Http(method) = op.kind else {
        return Refreshed {
            result: Err(failure),
            refetched: None,
        };
    };
    let replay = match csrf_next(method, &failure) {
        CsrfNext::No => {
            return Refreshed {
                result: Err(failure),
                refetched: None,
            };
        }
        CsrfNext::RefetchAndReplay => true,
        CsrfNext::RefetchOnly => false,
    };
    // The re-fetch carries the session's token like every request (ADR 0009 section 4.3).
    let fresh = match refetch_session(transport, csrf, hook).await {
        Ok(boot) => boot,
        Err(error @ ApiError::Unauthenticated) => {
            return Refreshed {
                result: Err(CallFailure::bare(error)),
                refetched: None,
            };
        }
        Err(_) => {
            return Refreshed {
                result: Err(failure),
                refetched: None,
            };
        }
    };
    if !replay {
        return Refreshed {
            result: Err(failure),
            refetched: Some(fresh),
        };
    }
    // The repeat is sent with the new token. A `401` of it ends the session that holds the token the call captured or the
    // one the repeat was sent with (a concurrent call may have adopted it); a newer, different sign-in is left alone.
    let new = fresh.csrf_token.expose().to_owned();
    let result = client_with(
        transport.clone(),
        Some(&new),
        hook,
        vec![captured, Some(new.clone())],
    )
    .call_detailed(op, path_params, query, body)
    .await;
    Refreshed {
        result,
        refetched: Some(fresh),
    }
}

/// The page's session, as the API entry sees it (#542). Implemented for every `session::StateCell`.
pub trait SessionLink: Clone + 'static {
    /// The CSRF token of the session as it is now, read when a call starts (`None`: not signed in).
    fn csrf_token(&self) -> Option<String>;
    /// The bootstrap re-fetched after a `403 csrf_failed` by a call that started while the session's token was `captured`.
    /// It is the session's truth only while the session still holds `captured`: a sign-in that landed since (another
    /// token) is newer than this bootstrap and is kept, and a sibling call that already adopted the same bootstrap
    /// leaves the state as that adopt made it.
    fn adopt(&self, captured: Option<&str>, fresh: &Bootstrap);
    /// A `401` answered a call made while the session's token was `captured`: ends that session, and only that one.
    fn ended(&self, captured: Option<&str>);
}

/// How [`SessionClient::recover_csrf`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// The bootstrap was re-fetched (and adopted while the session still held the captured token): repeat the request
    /// **once** with this token, the cookie's CSRF token (a [`Secret`]: `Debug` never prints it).
    Fresh(Secret),
    /// The re-fetch was answered `401`: the session the request was made under has ended (the hook did it) and there is
    /// nothing to repeat.
    SessionEnded,
    /// The re-fetch failed some other way: the session is untouched; show the original refusal.
    Failed,
}

/// The one entry of every API call of a page (#542, #640): each call reads the session's CSRF token **when it starts**
/// (never at page build) and sends it as the header, a `GET` that fails `403 csrf_failed` is repeated once after the
/// bootstrap was re-fetched once (the rule of the shared loop: a second `csrf_failed` is returned, never looped),
/// an unsafe method is not repeated (ADR 0009 section 3.2), the re-fetched bootstrap is handed to the session, and a
/// `401` anywhere in the call (first request, bootstrap fetch, repeat) ends the session the call was made under.
#[derive(Clone)]
pub struct SessionClient<T, L> {
    transport: T,
    link: L,
}

impl<T: Transport + Clone, L: SessionLink> SessionClient<T, L> {
    /// A client for the pages of `link`'s session.
    pub fn new(transport: T, link: L) -> Self {
        Self { transport, link }
    }

    /// Calls a plain HTTP operation and decodes the JSON success body.
    ///
    /// # Errors
    ///
    /// Any [`ApiError`]; a `401` has ended the session before it is returned.
    pub async fn call<R: DeserializeOwned, B: Serialize>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
        body: Option<&B>,
    ) -> Result<R, ApiError> {
        self.call_detailed(op, path_params, query, body)
            .await
            .map_err(|failure| failure.error)
    }

    /// As [`SessionClient::call`], and a failure also carries the error `code`, for a page that says more than the status does.
    ///
    /// # Errors
    ///
    /// A [`CallFailure`] whose `error` is what [`SessionClient::call`] returns.
    pub async fn call_detailed<R: DeserializeOwned, B: Serialize>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
        body: Option<&B>,
    ) -> Result<R, CallFailure> {
        let captured = self.link.csrf_token();
        let hook = self.end_hook();
        let refreshed = refresh_core(
            &self.transport,
            captured.as_deref(),
            Some(&hook),
            op,
            path_params,
            query,
            body,
        )
        .await;
        // A call that ended in `401` hands nothing to the session: the hook ended (or rightly kept) it already.
        let is_ended = matches!(&refreshed.result, Err(f) if f.error == ApiError::Unauthenticated);
        if !is_ended && let Some(fresh) = &refreshed.refetched {
            self.link.adopt(captured.as_deref(), fresh);
        }
        refreshed.result
    }

    /// Calls an operation that changes something, with the token of a fresh check when there is one (ADR 0020 section 5). It
    /// is never sent twice. After `403 csrf_failed` the session is read again as in [`SessionClient::call`], so the next try
    /// works; the failure is returned.
    ///
    /// # Errors
    ///
    /// The [`CallFailure`] of the one request, with the code and the `Retry-After` of the answer; a `401` has ended the
    /// session before it is returned.
    pub async fn change<R: DeserializeOwned, B: Serialize>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        body: Option<&B>,
        fresh: Option<Secret>,
    ) -> Result<R, CallFailure> {
        let captured = self.link.csrf_token();
        let hook = self.end_hook();
        let mut client = client_with(
            self.transport.clone(),
            captured.as_deref(),
            Some(&hook),
            vec![captured.clone()],
        );
        if let Some(token) = fresh {
            client = client.with_fresh(token);
        }
        let answer = client.call_detailed(op, path_params, &[], body).await;
        if let (Err(failure), OpKind::Http(method)) = (&answer, op.kind)
            && csrf_next(method, failure) != CsrfNext::No
        {
            self.recover_csrf(captured.as_deref()).await;
        }
        answer
    }

    /// The `csrf_failed` recovery of a request this client did not make: a raw media fetch (`clip`, `recap`, live HTTP)
    /// that the server refused `403 csrf_failed` ([`media_csrf_stale`]) while it carried the token `captured`. Fetches
    /// the bootstrap **once**, carrying `captured`, and hands it to the session exactly as [`SessionClient::call`] does
    /// (adopted only while the session still holds `captured`); the caller repeats its request **once** with
    /// [`Recovery::Fresh`]'s token and never asks again for that request. A `401` of the re-fetch ends the session
    /// `captured` belonged to (and only that one).
    pub async fn recover_csrf(&self, captured: Option<&str>) -> Recovery {
        let hook = self.end_hook();
        match refetch_session(&self.transport, captured, Some(&hook)).await {
            Ok(fresh) => {
                self.link.adopt(captured, &fresh);
                Recovery::Fresh(fresh.csrf_token.clone())
            }
            Err(ApiError::Unauthenticated) => Recovery::SessionEnded,
            Err(_) => Recovery::Failed,
        }
    }

    /// What a `401` runs: ends the session of the identity it is given.
    fn end_hook(&self) -> Hook {
        let link = self.link.clone();
        std::rc::Rc::new(move |identity: Option<&str>| link.ended(identity))
    }

    /// [`SessionClient::call`] for an operation with no request body.
    ///
    /// # Errors
    ///
    /// As [`SessionClient::call`].
    pub async fn get<R: DeserializeOwned>(
        &self,
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
    ) -> Result<R, ApiError> {
        self.call::<R, ()>(op, path_params, query, None).await
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::api::client::{CSRF_HEADER, Request, Response, TransportError};
    use crate::api::ops::{LIST_CAMERAS, LOGOUT};

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
                return out;
            }
        }
    }

    /// Answers from a script, in order, and records every request. An empty script is a network failure.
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
        fn urls(&self) -> Vec<String> {
            self.seen.borrow().iter().map(|r| r.url.clone()).collect()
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

    /// Records the requested waits and returns at once.
    #[derive(Default)]
    struct Waits(RefCell<Vec<u32>>, Cell<u32>);

    impl Sleeper for &Waits {
        fn sleep(&self, secs: u32) -> impl Future<Output = ()> {
            self.0.borrow_mut().push(secs);
            self.1.set(self.1.get().saturating_add(1));
            std::future::ready(())
        }
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the script holds transport results, so a network failure sits beside the answers"
    )]
    fn reply(
        status: u16,
        body: &str,
        retry_after: Option<&str>,
    ) -> Result<Response, TransportError> {
        Ok(Response {
            status,
            body: body.as_bytes().to_vec(),
            retry_after: retry_after.map(str::to_owned),
        })
    }

    fn boot(token: &str) -> Result<Response, TransportError> {
        reply(
            200,
            &format!(
                r#"{{"user":{{"name":"ann","role":"viewer"}},"csrf_token":"{token}","environment":"production","idle_expires_at_ms":1,"absolute_expires_at_ms":2}}"#
            ),
            None,
        )
    }

    const STANDIN: &str = r#"{"error":"unavailable"}"#;
    const CSRF: &str = r#"{"error":"csrf_failed"}"#;
    const ORIGIN: &str = r#"{"error":"origin_not_allowed"}"#;
    const CAMERAS: &str = r#"{"cameras":[]}"#;

    fn failure(status: u16, code: Option<&str>, retry: Option<u32>) -> CallFailure {
        CallFailure {
            error: if status == 401 {
                ApiError::Unauthenticated
            } else {
                ApiError::Status(status)
            },
            code: code.map(str::to_owned),
            retry_after: retry,
        }
    }

    // ---- parsing

    #[test]
    fn retry_after_is_delay_seconds_only() {
        use crate::api::client::parse_retry_after as p;
        for (v, want) in [
            ("5", Some(5)),
            ("0", Some(0)),
            ("007", Some(7)),
            ("999999999", Some(999_999_999)),
            ("1000000000", None),
            ("", None),
            ("-1", None),
            ("+5", None),
            ("5.0", None),
            (" 5", None),
            ("5 ", None),
            ("0x5", None),
            ("Wed, 21 Oct 2026 07:28:00 GMT", None),
            ("\u{0665}", None),
            ("99999999999999999999", None),
        ] {
            assert_eq!(p(v), want, "{v:?}");
        }
    }

    #[test]
    fn the_error_code_is_a_bounded_snake_case_word() {
        use crate::api::client::parse_error_code as p;
        let long = format!(r#"{{"error":"{}"}}"#, "a".repeat(65));
        let ok64 = format!(r#"{{"error":"{}"}}"#, "a".repeat(64));
        let a64 = "a".repeat(64);
        for (body, want) in [
            (CSRF, Some("csrf_failed")),
            (ORIGIN, Some("origin_not_allowed")),
            (
                r#"{"error":"too_many_attempts"}"#,
                Some("too_many_attempts"),
            ),
            (r#"{"error":"x9"}"#, Some("x9")),
            (ok64.as_str(), Some(a64.as_str())),
            (long.as_str(), None),
            (r#"{"error":""}"#, None),
            (r#"{"error":"CSRF_FAILED"}"#, None),
            (r#"{"error":"a b"}"#, None),
            (r#"{"error":"a\u0000b"}"#, None),
            (r#"{"error":"é"}"#, None),
            (r#"{"error":5}"#, None),
            (r#"{"err":"csrf_failed"}"#, None),
            ("", None),
            ("not json", None),
            ("null", None),
        ] {
            assert_eq!(p(body.as_bytes()).as_deref(), want, "{body:?}");
        }
    }

    #[test]
    fn a_failure_carries_the_code_and_the_delay_and_a_success_does_not_need_them() {
        let s = Script::new(vec![
            reply(503, STANDIN, Some("5")),
            reply(403, CSRF, None),
            reply(401, r#"{"error":"unauthorized"}"#, Some("junk")),
            reply(200, CAMERAS, Some("5")),
        ]);
        let c = Client::new(&s);
        let f = block_on(c.call_detailed::<crate::api::types::CameraList, ()>(
            &LIST_CAMERAS,
            &[],
            &[],
            None,
        ))
        .unwrap_err();
        assert_eq!(f, failure(503, Some("unavailable"), Some(5)));
        let f = block_on(c.call_detailed::<crate::api::types::CameraList, ()>(
            &LIST_CAMERAS,
            &[],
            &[],
            None,
        ))
        .unwrap_err();
        assert_eq!(f, failure(403, Some("csrf_failed"), None));
        let f = block_on(c.call_detailed::<crate::api::types::CameraList, ()>(
            &LIST_CAMERAS,
            &[],
            &[],
            None,
        ))
        .unwrap_err();
        assert_eq!(f, failure(401, Some("unauthorized"), None));
        assert!(
            block_on(c.call_detailed::<crate::api::types::CameraList, ()>(
                &LIST_CAMERAS,
                &[],
                &[],
                None
            ))
            .is_ok()
        );
    }

    // ---- the bootstrap and a 503 (TEST-9: every status x retry-after)

    #[test]
    fn the_bootstrap_decision_table() {
        for status in [200u16, 301, 400, 401, 403, 404, 429, 500, 502, 503, 504] {
            for retry in [None, Some(0), Some(5), Some(10), Some(11), Some(u32::MAX)] {
                let want = if status == 503 {
                    retry.map_or(BootstrapNext::Stop, |s| {
                        BootstrapNext::WaitThenRetry(s.min(MAX_RETRY_AFTER_SECS))
                    })
                } else {
                    BootstrapNext::Stop
                };
                assert_eq!(
                    bootstrap_next(&failure(status, None, retry)),
                    want,
                    "{status} {retry:?}"
                );
            }
        }
        // A transport failure carries no status and is never retried.
        let net = CallFailure {
            error: ApiError::Transport(TransportError::Network),
            code: None,
            retry_after: Some(5),
        };
        assert_eq!(bootstrap_next(&net), BootstrapNext::Stop);
    }

    #[test]
    fn the_permanent_stand_in_is_asked_once_and_never_waited_for() {
        let s = Script::new(vec![reply(503, STANDIN, None), boot("T")]);
        let w = Waits::default();
        let r = block_on(fetch_bootstrap(&&s, &&w));
        assert_eq!(r, Err(ApiError::Status(503)));
        assert_eq!(s.urls().len(), 1, "no second request");
        assert!(w.0.borrow().is_empty(), "no wait");
    }

    #[test]
    fn a_transient_503_is_retried_once_after_the_delay() {
        let s = Script::new(vec![reply(503, STANDIN, Some("5")), boot("T")]);
        let w = Waits::default();
        let r = block_on(fetch_bootstrap(&&s, &&w)).expect("second answer");
        assert_eq!(r.csrf_token.expose(), "T");
        assert_eq!(s.urls().len(), 2);
        assert_eq!(*w.0.borrow(), vec![5]);
    }

    #[test]
    fn a_second_503_is_final_even_with_a_delay() {
        let s = Script::new(vec![
            reply(503, STANDIN, Some("5")),
            reply(503, STANDIN, Some("5")),
            boot("T"),
        ]);
        let w = Waits::default();
        assert_eq!(
            block_on(fetch_bootstrap(&&s, &&w)),
            Err(ApiError::Status(503))
        );
        assert_eq!(s.urls().len(), 2, "exactly one retry");
        assert_eq!(w.1.get(), 1, "exactly one wait");
    }

    #[test]
    fn the_delay_is_capped() {
        for (given, waited) in [("0", 0), ("10", 10), ("11", 10), ("999999999", 10)] {
            let s = Script::new(vec![reply(503, STANDIN, Some(given)), boot("T")]);
            let w = Waits::default();
            assert!(block_on(fetch_bootstrap(&&s, &&w)).is_ok());
            assert_eq!(*w.0.borrow(), vec![waited], "{given}");
        }
    }

    #[test]
    fn an_unparseable_delay_is_the_stand_in_not_a_retry() {
        for junk in [
            "",
            "-1",
            "Wed, 21 Oct 2026 07:28:00 GMT",
            "1000000000",
            "5s",
        ] {
            let s = Script::new(vec![reply(503, STANDIN, Some(junk)), boot("T")]);
            let w = Waits::default();
            assert_eq!(
                block_on(fetch_bootstrap(&&s, &&w)),
                Err(ApiError::Status(503)),
                "{junk:?}"
            );
            assert_eq!(s.urls().len(), 1, "{junk:?}");
        }
    }

    #[test]
    fn other_statuses_are_never_retried_at_bootstrap() {
        for status in [401u16, 403, 429, 500, 502, 504] {
            let s = Script::new(vec![reply(status, "{}", Some("5")), boot("T")]);
            let w = Waits::default();
            let want = if status == 401 {
                ApiError::Unauthenticated
            } else {
                ApiError::Status(status)
            };
            assert_eq!(block_on(fetch_bootstrap(&&s, &&w)), Err(want), "{status}");
            assert_eq!(s.urls().len(), 1, "{status}");
            assert!(w.0.borrow().is_empty());
        }
        let s = Script::new(vec![Err(TransportError::Network), boot("T")]);
        let w = Waits::default();
        assert_eq!(
            block_on(fetch_bootstrap(&&s, &&w)),
            Err(ApiError::Transport(TransportError::Network))
        );
        assert_eq!(s.urls().len(), 1);
    }

    #[test]
    fn a_success_is_one_request() {
        let s = Script::new(vec![boot("T"), boot("U")]);
        let w = Waits::default();
        assert!(block_on(fetch_bootstrap(&&s, &&w)).is_ok());
        assert_eq!(s.urls().len(), 1);
    }

    // ---- csrf_failed (TEST-9: every method x status x code)

    #[test]
    fn the_csrf_decision_table() {
        let methods = [
            Method::Get,
            Method::Post,
            Method::Put,
            Method::Patch,
            Method::Delete,
        ];
        let codes = [
            None,
            Some("csrf_failed"),
            Some("origin_not_allowed"),
            Some("forbidden"),
            Some("insecure_transport"),
            Some("CSRF_FAILED"),
        ];
        for method in methods {
            for status in [200u16, 400, 401, 403, 404, 429, 500, 503] {
                for code in codes {
                    let want = if status == 403 && code == Some("csrf_failed") {
                        if method == Method::Get {
                            CsrfNext::RefetchAndReplay
                        } else {
                            CsrfNext::RefetchOnly
                        }
                    } else {
                        CsrfNext::No
                    };
                    assert_eq!(
                        csrf_next(method, &failure(status, code, None)),
                        want,
                        "{method:?} {status} {code:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_get_that_fails_csrf_refetches_once_and_repeats_once_with_the_new_token() {
        let s = Script::new(vec![
            reply(403, CSRF, None),
            boot("NEW"),
            reply(200, CAMERAS, None),
        ]);
        let r = block_on(
            call_with_csrf_refresh::<_, crate::api::types::CameraList, ()>(
                &&s,
                "OLD",
                &LIST_CAMERAS,
                &[],
                &[],
                None,
            ),
        );
        assert!(r.result.is_ok());
        assert_eq!(r.new_csrf(), Some("NEW"));
        assert_eq!(
            s.urls(),
            [
                LIST_CAMERAS.path.as_str(),
                GET_SESSION.path.as_str(),
                LIST_CAMERAS.path.as_str()
            ]
        );
        assert_eq!(s.csrf_of(0).as_deref(), Some("OLD"));
        assert_eq!(s.csrf_of(2).as_deref(), Some("NEW"));
    }

    #[test]
    fn the_repeat_is_not_repeated_again() {
        let s = Script::new(vec![
            reply(403, CSRF, None),
            boot("NEW"),
            reply(403, CSRF, None),
            boot("NEWER"),
            reply(200, CAMERAS, None),
        ]);
        let r = block_on(
            call_with_csrf_refresh::<_, crate::api::types::CameraList, ()>(
                &&s,
                "OLD",
                &LIST_CAMERAS,
                &[],
                &[],
                None,
            ),
        );
        assert_eq!(
            r.result.as_ref().map(|_| ()).map_err(Clone::clone),
            Err(ApiError::Status(403))
        );
        assert_eq!(s.urls().len(), 3, "one refetch, one repeat, then stop");
        assert_eq!(r.new_csrf(), Some("NEW"));
    }

    #[test]
    fn an_unsafe_request_refetches_for_the_token_and_is_not_replayed() {
        let s = Script::new(vec![
            reply(403, CSRF, None),
            boot("NEW"),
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
        assert_eq!(r.result, Err(ApiError::Status(403)));
        assert_eq!(r.new_csrf(), Some("NEW"));
        assert_eq!(
            s.urls(),
            [GET_SESSION.path.as_str(), GET_SESSION.path.as_str()]
        );
        assert_eq!(
            s.seen
                .borrow()
                .iter()
                .filter(|q| q.method == Method::Delete)
                .count(),
            1
        );
    }

    #[test]
    fn origin_not_allowed_never_refetches() {
        for method_op in [&LIST_CAMERAS, &LOGOUT] {
            let s = Script::new(vec![
                reply(403, ORIGIN, None),
                boot("NEW"),
                reply(200, CAMERAS, None),
            ]);
            let r = block_on(call_with_csrf_refresh::<_, serde_json::Value, ()>(
                &&s,
                "OLD",
                method_op,
                &[],
                &[],
                None,
            ));
            assert_eq!(
                r.result.as_ref().map(|_| ()).map_err(Clone::clone),
                Err(ApiError::Status(403))
            );
            assert_eq!(r.new_csrf(), None);
            assert_eq!(s.urls().len(), 1, "{}", method_op.id);
        }
    }

    #[test]
    fn a_failed_refetch_leaves_the_first_error_and_a_401_ends_the_session() {
        for (second, want) in [
            (reply(401, "{}", None), ApiError::Unauthenticated),
            (reply(503, STANDIN, None), ApiError::Status(403)),
            (reply(500, "{}", None), ApiError::Status(403)),
            (Err(TransportError::Network), ApiError::Status(403)),
            (reply(200, "not json", None), ApiError::Status(403)),
        ] {
            let s = Script::new(vec![
                reply(403, CSRF, None),
                second,
                reply(200, CAMERAS, None),
            ]);
            let r = block_on(
                call_with_csrf_refresh::<_, crate::api::types::CameraList, ()>(
                    &&s,
                    "OLD",
                    &LIST_CAMERAS,
                    &[],
                    &[],
                    None,
                ),
            );
            assert_eq!(
                r.result.as_ref().map(|_| ()).map_err(Clone::clone),
                Err(want)
            );
            assert_eq!(r.new_csrf(), None);
            assert_eq!(s.urls().len(), 2, "no repeat after a failed refetch");
        }
    }

    #[test]
    fn a_call_that_succeeds_or_fails_otherwise_makes_one_request() {
        for status in [200u16, 400, 401, 404, 500, 503] {
            let s = Script::new(vec![reply(status, CAMERAS, Some("5")), boot("NEW")]);
            let r = block_on(call_with_csrf_refresh::<_, serde_json::Value, ()>(
                &&s,
                "OLD",
                &LIST_CAMERAS,
                &[],
                &[],
                None,
            ));
            assert_eq!(r.result.is_ok(), status == 200);
            assert_eq!(r.new_csrf(), None);
            assert_eq!(s.urls().len(), 1, "{status}");
        }
    }

    #[test]
    fn a_refreshed_result_never_prints_the_token() {
        let s = Script::new(vec![reply(403, CSRF, None), boot("SECRET-NEW-TOKEN")]);
        let r = block_on(call_with_csrf_refresh::<_, (), ()>(
            &&s,
            "SECRET-OLD",
            &LOGOUT,
            &[],
            &[],
            None,
        ));
        assert_eq!(r.new_csrf(), Some("SECRET-NEW-TOKEN"));
        let shown = format!("{r:?}");
        assert!(
            !shown.contains("SECRET-NEW-TOKEN") && !shown.contains("SECRET-OLD"),
            "{shown}"
        );
    }
}
