//! #640: the `401` hook of the API client, through the public API only (the guard's own scan tests live in
//! `api_401_scan.rs`).

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{ApiError, Client, Request, Response, Transport, TransportError};
use wardenlens_ui::api::ops::HEALTH;
use wardenlens_ui::api::types::Health;

// ---- the client hook (public API) ----------------------------------------------------------------------------------

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
    }
}

struct Fake {
    seen: RefCell<Vec<Request>>,
    status: u16,
    body: Vec<u8>,
}

impl Fake {
    fn new(status: u16, body: &str) -> Self {
        Self {
            seen: RefCell::new(Vec::new()),
            status,
            body: body.as_bytes().to_vec(),
        }
    }
}

impl Transport for &Fake {
    fn send(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>> {
        self.seen.borrow_mut().push(req);
        std::future::ready(Ok(Response {
            status: self.status,
            body: self.body.clone(),
            retry_after: Some("5".into()),
        }))
    }
}

fn hooked<'a>(fake: &'a Fake, runs: &Rc<Cell<u32>>) -> Client<&'a Fake> {
    let runs = Rc::clone(runs);
    Client::new(fake).with_unauthenticated(move || runs.set(runs.get().saturating_add(1)))
}

#[test]
fn the_hook_survives_with_csrf_either_order_and_the_csrf_header_is_sent() {
    let runs = Rc::new(Cell::new(0));
    let fake = Fake::new(401, r#"{"code":"unauthenticated"}"#);
    let a = hooked(&fake, &runs).with_csrf("tok".into());
    let r: Result<Health, _> = block_on(a.get(&HEALTH, &[], &[]));
    assert_eq!(r, Err(ApiError::Unauthenticated));
    let r2 = Rc::clone(&runs);
    let b = Client::new(&fake)
        .with_csrf("tok".into())
        .with_unauthenticated(move || r2.set(r2.get().saturating_add(1)));
    let r: Result<Health, _> = block_on(b.get(&HEALTH, &[], &[]));
    assert_eq!(r, Err(ApiError::Unauthenticated));
    assert_eq!(runs.get(), 2);
    assert!(fake.seen.borrow().iter().all(|q| {
        q.headers
            .iter()
            .any(|(n, v)| n.eq_ignore_ascii_case("x-wardenlens-csrf") && v == "tok")
    }));
}

#[test]
fn a_401_keeps_its_code_and_retry_after_through_the_hook_and_any_401_body_runs_it() {
    for body in [
        "",
        "not json",
        r#"{"code":"unauthenticated"}"#,
        r#"{"code":"csrf_failed"}"#,
        "\u{0}\u{ffff}",
    ] {
        let runs = Rc::new(Cell::new(0));
        let fake = Fake::new(401, body);
        let r: Result<Health, _> =
            block_on(hooked(&fake, &runs).call_detailed::<_, ()>(&HEALTH, &[], &[], None));
        let f = r.expect_err("a 401 fails");
        assert_eq!(f.error, ApiError::Unauthenticated, "{body:?}");
        assert_eq!(f.retry_after, Some(5), "{body:?}");
        assert_eq!(runs.get(), 1, "{body:?}");
    }
}

#[test]
fn the_hook_runs_once_per_401_over_many_calls_and_never_for_a_success() {
    let runs = Rc::new(Cell::new(0));
    let bad = Fake::new(401, "");
    let good = Fake::new(200, r#"{"status":"ok","remote":"up"}"#);
    let c401 = hooked(&bad, &runs);
    let c200 = hooked(&good, &runs);
    for i in 1..=50_u32 {
        let r: Result<Health, _> = block_on(c401.get(&HEALTH, &[], &[]));
        assert!(r.is_err());
        let r: Result<Health, _> = block_on(c200.get(&HEALTH, &[], &[]));
        assert!(r.is_ok());
        assert_eq!(runs.get(), i);
    }
    // The hook ran before the error was returned: one request per call, no retry from inside the client.
    assert_eq!(bad.seen.borrow().len(), 50);
}

#[test]
fn a_hook_runs_before_the_caller_sees_the_error() {
    let order: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let fake = Fake::new(401, "");
    let o = Rc::clone(&order);
    let client = Client::new(&fake).with_unauthenticated(move || o.borrow_mut().push("hook"));
    let r: Result<Health, _> = block_on(client.get(&HEALTH, &[], &[]));
    order.borrow_mut().push("caller");
    assert!(r.is_err());
    assert_eq!(*order.borrow(), vec!["hook", "caller"]);
}
