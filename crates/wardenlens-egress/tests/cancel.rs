//! Dropping a request leaves nothing behind (#349). One test in a binary of its own: it counts the
//! sockets of the whole process.

#![expect(
    clippy::expect_used,
    reason = "test support helpers of an integration test (clippy.toml allows this only inside #[test] fns)"
)]

#[expect(dead_code, reason = "this binary needs a part of the fakes")]
mod common;

use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use common::{BlackHole, FakeResolver, NAME, Script, connector, request};
use tokio::runtime::Handle;
use wardenlens_core::mode::{Connector, EgressPurpose, Mode};

/// The open sockets of this process.
fn sockets() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .expect("procfs")
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .filter(|target| target.to_string_lossy().starts_with("socket:"))
        .count()
}

fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut Context::from_waker(Waker::noop()))
}

#[tokio::test]
async fn a_dropped_request_leaves_no_socket_and_no_task() {
    let hole = BlackHole::new();
    let tasks = || Handle::current().metrics().num_alive_tasks();
    let before = (sockets(), tasks());
    let (_mode, plain) = connector(Mode::Privacy, &FakeResolver::answers(&["127.0.0.1"]));

    // Dropped while it connects.
    let mut connecting = Box::pin(plain.connect(request(EgressPurpose::Camera, NAME, hole.port())));
    assert!(poll_once(connecting.as_mut()).is_pending());
    assert_eq!(sockets(), before.0 + 1, "the attempt has a socket");
    drop(connecting);
    assert_eq!((sockets(), tasks()), before);

    // Dropped while it resolves: there is no socket yet.
    let resolver = FakeResolver::new(Script::Never);
    let (_mode, plain) = connector(Mode::Privacy, &resolver);
    let mut resolving = Box::pin(plain.connect(request(EgressPurpose::Camera, NAME, hole.port())));
    assert!(poll_once(resolving.as_mut()).is_pending());
    assert_eq!((resolver.calls(), sockets()), (1, before.0));
    drop(resolving);
    assert_eq!((sockets(), tasks()), before);

    // `approve` never has one.
    let (_mode, plain) = connector(Mode::Privacy, &FakeResolver::answers(&["127.0.0.1"]));
    let mut approving = Box::pin(plain.approve(request(EgressPurpose::Camera, NAME, hole.port())));
    let lease = poll_once(approving.as_mut());
    assert!(matches!(lease, Poll::Ready(Ok(_))), "nothing to wait for");
    assert_eq!((sockets(), tasks()), before);
}
