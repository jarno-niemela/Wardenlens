//! Adversary round 2 for #283: response handling of the API client for operations without a JSON success body, and
//! request-header hygiene (ADR 0010 section 7). Public API only.

use std::cell::RefCell;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use wardenlens_ui::api::client::{
    ApiError, CSRF_HEADER, Client, Request, Response, Transport, TransportError,
};
use wardenlens_ui::api::ops::{HEALTH, Method, Op, OpKind};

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

impl Transport for &Fake {
    fn send(&self, req: Request) -> impl Future<Output = Result<Response, TransportError>> {
        self.seen.borrow_mut().push(req);
        std::future::ready(Ok(Response {
            status: self.status,
            body: self.body.clone(),
            retry_after: None,
        }))
    }
}

/// An operation with no JSON success body (`response: None`), like a `204 No Content` delete.
const DELETE_NO_CONTENT: Op = Op {
    id: "delete_thing",
    kind: OpKind::Http(Method::Delete),
    response: None,
    ..HEALTH
};

#[test]
fn a_204_with_an_empty_body_succeeds_for_an_operation_without_a_response_type() {
    let fake = Fake {
        seen: RefCell::new(Vec::new()),
        status: 204,
        body: Vec::new(),
    };
    let r: Result<(), ApiError> =
        block_on(Client::new(&fake).call::<(), ()>(&DELETE_NO_CONTENT, &[], &[], None));
    assert_eq!(
        r,
        Ok(()),
        "a successful no-content response must not be a decode error"
    );
    assert_eq!(fake.seen.borrow().len(), 1);
}

#[test]
fn the_csrf_header_is_attached_to_a_delete_too() {
    let fake = Fake {
        seen: RefCell::new(Vec::new()),
        status: 200,
        body: b"null".to_vec(),
    };
    let _: Result<(), ApiError> =
        block_on(Client::new(&fake).with_csrf("t0k".into()).call::<(), ()>(
            &DELETE_NO_CONTENT,
            &[],
            &[],
            None,
        ));
    let seen = fake.seen.borrow();
    assert_eq!(seen[0].method, Method::Delete);
    assert!(seen[0].headers.contains(&(CSRF_HEADER, "t0k".to_owned())));
    assert!(seen[0].body.is_none());
}
