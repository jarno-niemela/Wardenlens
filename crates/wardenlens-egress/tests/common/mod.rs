//! Fakes shared by the tests: a scripted resolver, a loopback listener that counts its
//! connections, and requests. No test makes a DNS query or leaves the loopback interface.

#![expect(
    clippy::expect_used,
    reason = "test support helpers of an integration test (clippy.toml allows this only inside #[test] fns)"
)]

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use wardenlens_core::camera::Host;
use wardenlens_core::mode::{EgressPurpose, EgressRequest, Mode};
use wardenlens_egress::{Resolver, TokioConnector};

/// The synthetic name of every request by name.
pub(crate) const NAME: &str = "cam.example.invalid";

/// What the fake resolver does.
#[derive(Clone)]
pub(crate) enum Script {
    Answers(Vec<IpAddr>),
    Fails,
    Never,
    /// Answers after this much (virtual) time.
    Late(Duration, Vec<IpAddr>),
}

struct Shared {
    script: Mutex<Script>,
    calls: AtomicUsize,
    names: Mutex<Vec<String>>,
}

#[derive(Clone)]
pub(crate) struct FakeResolver(Arc<Shared>);

impl FakeResolver {
    pub(crate) fn new(script: Script) -> Self {
        Self(Arc::new(Shared {
            script: Mutex::new(script),
            calls: AtomicUsize::new(0),
            names: Mutex::new(Vec::new()),
        }))
    }

    pub(crate) fn answers(ips: &[&str]) -> Self {
        Self::new(Script::Answers(addrs(ips)))
    }

    pub(crate) fn calls(&self) -> usize {
        self.0.calls.load(Ordering::SeqCst)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.0.names.lock().expect("lock").clone()
    }
}

impl Resolver for FakeResolver {
    async fn resolve(&self, name: &str) -> io::Result<Vec<IpAddr>> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        self.0.names.lock().expect("lock").push(name.to_owned());
        let script = self.0.script.lock().expect("lock").clone();
        match script {
            Script::Answers(ips) => Ok(ips),
            Script::Fails => Err(io::Error::other(format!("no such name: {name}"))),
            Script::Never => std::future::pending().await,
            Script::Late(after, ips) => {
                tokio::time::sleep(after).await;
                Ok(ips)
            }
        }
    }
}

pub(crate) fn addrs(ips: &[&str]) -> Vec<IpAddr> {
    ips.iter().map(|t| t.parse().expect("an address")).collect()
}

/// A connector in `mode`. The sender is returned so that a test can change the mode.
pub(crate) fn connector(
    mode: Mode,
    resolver: &FakeResolver,
) -> (watch::Sender<Mode>, TokioConnector<FakeResolver>) {
    let (sender, receiver) = watch::channel(mode);
    (sender, TokioConnector::new(receiver, resolver.clone()))
}

pub(crate) fn request(purpose: EgressPurpose, host: &str, port: u16) -> EgressRequest {
    EgressRequest {
        purpose,
        host: Host::new(host).expect("a valid host"),
        port,
    }
}

/// A listener on 127.0.0.1. The kernel completes a loopback connection before `connect` returns,
/// so every connection made so far is waiting when [`Listener::accepts`] is called.
pub(crate) struct Listener(std::net::TcpListener);

impl Listener {
    pub(crate) fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        Self(listener)
    }

    pub(crate) fn addr(&self) -> SocketAddr {
        self.0.local_addr().expect("address")
    }

    pub(crate) fn port(&self) -> u16 {
        self.addr().port()
    }

    /// The number of connections since the last call.
    pub(crate) fn accepts(&self) -> usize {
        std::iter::from_fn(|| match self.0.accept() {
            Ok(connection) => Some(connection),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
            Err(e) => panic_on(&e),
        })
        .count()
    }
}

#[expect(clippy::panic, reason = "a broken listener must fail the test")]
fn panic_on(e: &io::Error) -> ! {
    panic!("accept failed: {e}")
}

/// A loopback port that ignores new connection attempts: its accept queue of one is full, so the
/// kernel drops the next SYN. The caller keeps the values alive.
pub(crate) struct BlackHole {
    listener: tokio::net::TcpListener,
    _queued: std::net::TcpStream,
}

impl BlackHole {
    pub(crate) fn new() -> Self {
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        socket
            .bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("bind");
        let listener = socket.listen(0).expect("listen");
        let queued =
            std::net::TcpStream::connect(listener.local_addr().expect("address")).expect("queued");
        Self {
            listener,
            _queued: queued,
        }
    }

    pub(crate) fn port(&self) -> u16 {
        self.listener.local_addr().expect("address").port()
    }
}

/// A bound port of `ip` that is not listening, so it refuses connections while this is held.
pub(crate) fn refusing(ip: [u8; 4], port: u16) -> (tokio::net::TcpSocket, u16) {
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket.bind(SocketAddr::from((ip, port))).expect("bind");
    let port = socket.local_addr().expect("address").port();
    (socket, port)
}
