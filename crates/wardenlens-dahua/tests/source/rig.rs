//! The rig: a fake connector that hands the test the camera's end of an in-memory pipe, a fake
//! CGI server that reads requests and writes raw HTTP, and clocks that follow the paused `tokio` clock.
//!
//! A test runs the source and the camera's script side by side with `join!`, so both wait on each
//! other's bytes, never on time. [`paused`] is the hang guard of TEST-5 (a): the runtime runs on
//! its own thread and the test gives up after 30 s of real time.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "integration-test helper outside #[test] fns"
)]

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex,
};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wardenlens_core::camera::{CameraId, Credential, CredentialSource, Host};
use wardenlens_core::config::bind::BindClass;
use wardenlens_core::connection::JitterSource;
use wardenlens_core::events::{
    Arrival, EventKind, EventSource, RawSignal, SignalSource, SignalState, SourceError, SourceItem,
};
use wardenlens_core::mode::{
    ApprovedAddr, Connector, EgressError, EgressPurpose, EgressRequest, Mode,
};
use wardenlens_core::time::{Clock, MonoMs, MonotonicClock, Timestamp, UnixMs};
use wardenlens_dahua::{DahuaSource, Target};

pub(crate) const USER: &str = "wl-user";
pub(crate) const PASSWORD: &str = "correct horse";
pub(crate) const NONCE: &str = "1234567890";
pub(crate) const HOST: &str = "192.0.2.10";
pub(crate) const WALL0: i64 = 1_700_000_000_000;

/// Runs `test` on a paused current-thread runtime on its own thread, with a 30 s hang guard.
pub(crate) fn paused<F>(test: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .expect("runtime")
                .block_on(test);
        }));
        let _ = tx.send(outcome);
    });
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(e) => panic!("the test did not finish in 30 s (a hang or a busy loop): {e}"),
    }
}

// ---- clocks, jitter, credentials ----

/// Both clocks: the paused `tokio` clock plus `skew` ms; the wall adds its own base.
#[derive(Clone)]
pub(crate) struct Time {
    origin: Instant,
    pub(crate) skew: Arc<AtomicU64>,
    pub(crate) wall_base: Arc<AtomicI64>,
}

impl Time {
    pub(crate) fn ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).expect("ms")
            + self.skew.load(Ordering::SeqCst)
    }
}

impl MonotonicClock for Time {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.ms())
    }
}

pub(crate) struct WallTime(Time);

impl Clock for WallTime {
    fn now(&self) -> Timestamp {
        let base = self.0.wall_base.load(Ordering::SeqCst);
        Timestamp::from_unix_millis(base + i64::try_from(self.0.ms()).expect("ms"))
    }
}

/// Jitter 0: the first delay is the base (2 s), later ones three quarters of the exponential.
pub(crate) struct Zero;
impl JitterSource for Zero {
    fn next_u64(&mut self) -> u64 {
        0
    }
}

#[derive(Debug, thiserror::Error)]
#[error("vault text that must not be repeated")]
pub(crate) struct VaultError;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Vault {
    Has,
    Empty,
    Broken,
}

#[derive(Clone)]
pub(crate) struct Creds(pub(crate) Arc<Mutex<Vault>>);

impl CredentialSource for Creds {
    type Error = VaultError;
    fn credential(&self, camera: &CameraId) -> Result<Option<Credential>, VaultError> {
        assert_eq!(camera.as_str(), "cam-a");
        match *self.0.lock().expect("vault") {
            Vault::Has => Ok(Some(Credential::new(
                USER,
                SecretString::from(PASSWORD.to_owned()),
            ))),
            Vault::Empty => Ok(None),
            Vault::Broken => Err(VaultError),
        }
    }
}

// ---- the connector ----

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    Dial,
    DenyMode,
    DenyAddress,
    Unreachable,
    Hang,
}

/// The source's end of the pipe. `tick` advances the injected clock on every read that returns
/// data, which is how a flooding peer makes time pass without the source ever waiting.
pub(crate) struct Pipe {
    inner: DuplexStream,
    time: Time,
    tick: Arc<AtomicU64>,
}

impl AsyncRead for Pipe {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if polled.is_ready() {
            self.time
                .skew
                .fetch_add(self.tick.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        polled
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(crate) struct Net {
    pub(crate) policy: Mutex<Policy>,
    /// Requests put to the connector, whatever it answered.
    pub(crate) requests: AtomicUsize,
    /// Connections opened.
    pub(crate) dials: AtomicUsize,
    /// Bytes the pipe holds in each direction.
    pub(crate) pipe: AtomicUsize,
    pub(crate) tick: Arc<AtomicU64>,
    time: Time,
    cameras: mpsc::UnboundedSender<DuplexStream>,
}

#[derive(Clone)]
pub(crate) struct Dialer(Arc<Net>);

impl Connector for Dialer {
    type Stream = Pipe;

    async fn connect(&self, request: EgressRequest) -> Result<Pipe, EgressError> {
        assert_eq!(request.purpose, EgressPurpose::Camera);
        assert_eq!((request.host.expose().as_str(), request.port), (HOST, 8080));
        self.0.requests.fetch_add(1, Ordering::SeqCst);
        let (mode, purpose) = (Mode::Privacy, request.purpose);
        let policy = *self.0.policy.lock().expect("policy");
        match policy {
            Policy::Dial => {}
            Policy::DenyMode => {
                return Err(EgressError::Denied {
                    mode,
                    purpose,
                    needed: Mode::Full,
                });
            }
            Policy::DenyAddress => {
                return Err(EgressError::DeniedAddress {
                    mode,
                    purpose,
                    class: BindClass::Public,
                });
            }
            Policy::Unreachable => return Err(EgressError::Unreachable { mode, purpose }),
            Policy::Hang => std::future::pending().await,
        }
        self.0.dials.fetch_add(1, Ordering::SeqCst);
        let (ours, theirs) = duplex(self.0.pipe.load(Ordering::SeqCst));
        self.0.cameras.send(theirs).expect("the test is listening");
        Ok(Pipe {
            inner: ours,
            time: self.0.time.clone(),
            tick: self.0.tick.clone(),
        })
    }

    /// Never used: a source that called it would get no connection.
    fn approve(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<ApprovedAddr, EgressError>> + Send {
        std::future::ready(Err(EgressError::Unreachable {
            mode: Mode::Privacy,
            purpose: request.purpose,
        }))
    }
}

// ---- the fake camera ----

/// A request the camera read: its request line and its header lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request(pub(crate) String);

impl Request {
    pub(crate) fn line(&self) -> &str {
        self.0.lines().next().expect("a request line")
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.0.lines().skip(1).find_map(|l| {
            let (n, v) = l.split_once(": ")?;
            n.eq_ignore_ascii_case(name).then_some(v)
        })
    }

    pub(crate) fn authorization(&self) -> &str {
        self.header("authorization").expect("a credential")
    }

    /// The value of one Digest parameter of the synthetic inputs, which need no unescaping.
    pub(crate) fn param(&self, name: &str) -> Option<&str> {
        let rest = self.authorization().strip_prefix("Digest ")?;
        rest.split(", ").find_map(|p| {
            let (n, v) = p.split_once('=')?;
            (n == name).then(|| v.trim_matches('"'))
        })
    }
}

fn md5_hex(text: &str) -> String {
    use md5::Digest as _;
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in md5::Md5::digest(text.as_bytes()) {
        write!(out, "{b:02x}").expect("hex");
    }
    out
}

pub(crate) const URI: &str = "/cgi-bin/eventManager.cgi?action=attach&codes=[All]";
pub(crate) const REALM: &str = "Login to device, channel 1";

/// A challenge in the form of note 10.1: no `algorithm`, a comma in the realm.
pub(crate) fn challenge(nonce: &str) -> String {
    format!("Digest realm=\"{REALM}\", qop=\"auth\", nonce=\"{nonce}\", opaque=\"op\"")
}

/// A 401 with one `WWW-Authenticate` per item. The connection stays open.
pub(crate) fn unauthorized(challenges: &[&str]) -> String {
    let mut head = "HTTP/1.1 401 Unauthorized\r\n".to_owned();
    for c in challenges {
        head = head + "WWW-Authenticate: " + c + "\r\n";
    }
    head + "Content-Length: 5\r\n\r\nnope\n"
}

pub(crate) fn status(code: u16) -> String {
    format!("HTTP/1.1 {code} Text\r\nContent-Length: 0\r\n\r\n")
}

/// The documented response head of note 3.1 (without `Expires`).
pub(crate) const OK: &str = "HTTP/1.1 200 OK\r\nCache-Control: no-cache\r\nPragma: no-cache\r\n\
    Connection: close\r\nContent-Type: multipart/x-mixed-replace; boundary=myboundary\r\n\r\n";

/// One part as in note 4.1 to 4.3, with the line end after its body.
pub(crate) fn part(body: &str) -> String {
    format!(
        "--myboundary\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}\r\n",
        body.len()
    )
}

pub(crate) fn event(action: &str, index: u32) -> String {
    part(&format!("Code=VideoMotion;action={action};index={index}"))
}

/// The camera's end of one connection.
pub(crate) struct Camera {
    pub(crate) wire: DuplexStream,
    buf: Vec<u8>,
}

impl Camera {
    pub(crate) fn new(wire: DuplexStream) -> Self {
        Self {
            wire,
            buf: Vec::new(),
        }
    }

    /// The next request, or `None` when the source closed the connection.
    pub(crate) async fn try_read(&mut self) -> Option<Request> {
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = self.buf.drain(..end + 4).collect();
                return Some(Request(String::from_utf8(head).expect("text")));
            }
            let mut chunk = [0_u8; 1024];
            match self.wire.read(&mut chunk).await {
                Ok(n) if n > 0 => self.buf.extend_from_slice(&chunk[..n]),
                _ => return None,
            }
        }
    }

    /// The next request, which must carry no credential.
    pub(crate) async fn read_plain(&mut self) -> Request {
        let request = self.try_read().await.expect("a request, not a close");
        assert_eq!(request.line(), format!("GET {URI} HTTP/1.1"));
        assert_eq!(request.header("host"), Some("192.0.2.10:8080"));
        assert_eq!(request.header("authorization"), None);
        request
    }

    /// The next request, which must answer `challenge(nonce)` correctly.
    pub(crate) async fn read_digest(&mut self, nonce: &str) -> Request {
        let request = self.try_read().await.expect("a login, not a close");
        Self::check_digest(&request, nonce);
        request
    }

    fn check_digest(request: &Request, nonce: &str) {
        assert_eq!(request.line(), format!("GET {URI} HTTP/1.1"));
        let param = |name| request.param(name).expect("a parameter");
        let a1 = md5_hex(&format!("{USER}:{REALM}:{PASSWORD}"));
        let a2 = md5_hex(&format!("GET:{URI}"));
        let (nc, cnonce) = (param("nc"), param("cnonce"));
        let want = md5_hex(&format!("{a1}:{nonce}:{nc}:{cnonce}:auth:{a2}"));
        assert_eq!(param("response"), want);
        assert_eq!((param("uri"), param("nonce")), (URI, nonce));
        assert_eq!((param("username"), param("opaque")), (USER, "op"));
        assert_eq!(request.param("algorithm"), None);
        assert_eq!(cnonce.len(), 32);
    }

    /// Waits until the source has closed its end.
    pub(crate) async fn closed(&mut self) {
        assert_eq!(self.try_read().await, None, "expected a close");
    }

    pub(crate) async fn send(&mut self, text: &str) {
        self.wire
            .write_all(text.as_bytes())
            .await
            .expect("the source reads");
    }

    /// Up to the login, which it returns unanswered.
    pub(crate) async fn until_login(&mut self) -> Request {
        self.read_plain().await;
        self.send(&unauthorized(&[&challenge(NONCE)])).await;
        self.read_digest(NONCE).await
    }

    /// Challenges a plain request and returns once a login has come. `false` when the source
    /// closed instead, to answer on another connection.
    pub(crate) async fn login_or_close(&mut self) -> bool {
        while let Some(request) = self.try_read().await {
            if request.header("authorization").is_some() {
                Self::check_digest(&request, NONCE);
                return true;
            }
            self.send(&unauthorized(&[&challenge(NONCE)])).await;
        }
        false
    }

    pub(crate) async fn accept(&mut self) {
        self.until_login().await;
        self.send(OK).await;
    }
}

// ---- the rig ----

pub(crate) type Source = DahuaSource<Dialer, Creds, WallTime, Time, Zero>;

pub(crate) struct Rig {
    pub(crate) src: Source,
    pub(crate) net: Arc<Net>,
    pub(crate) time: Time,
    pub(crate) vault: Arc<Mutex<Vault>>,
    cameras: mpsc::UnboundedReceiver<DuplexStream>,
}

pub(crate) fn cam() -> CameraId {
    CameraId::new("cam-a").expect("id")
}

pub(crate) fn target() -> Target {
    Target::new(
        cam(),
        Host::new(HOST).expect("host"),
        std::num::NonZeroU16::new(8080).expect("port"),
        0,
    )
}

pub(crate) fn rig() -> Rig {
    rig_for(target())
}

pub(crate) fn rig_for(target: Target) -> Rig {
    let time = Time {
        origin: Instant::now(),
        skew: Arc::new(AtomicU64::new(0)),
        wall_base: Arc::new(AtomicI64::new(WALL0)),
    };
    let (tx, cameras) = mpsc::unbounded_channel();
    let net = Arc::new(Net {
        policy: Mutex::new(Policy::Dial),
        requests: AtomicUsize::new(0),
        dials: AtomicUsize::new(0),
        pipe: AtomicUsize::new(1024 * 1024),
        tick: Arc::new(AtomicU64::new(0)),
        time: time.clone(),
        cameras: tx,
    });
    let vault = Arc::new(Mutex::new(Vault::Has));
    Rig {
        src: DahuaSource::new(
            target,
            Dialer(net.clone()),
            Creds(vault.clone()),
            WallTime(time.clone()),
            time.clone(),
            Zero,
        ),
        net,
        time,
        vault,
        cameras,
    }
}

impl Rig {
    pub(crate) fn parts(&mut self) -> (&mut Source, &mut mpsc::UnboundedReceiver<DuplexStream>) {
        (&mut self.src, &mut self.cameras)
    }

    /// Runs `next` beside a script for the next connection the source opens.
    pub(crate) async fn with_camera<T, F>(
        &mut self,
        script: impl FnOnce(Camera) -> F,
    ) -> (Result<SourceItem, SourceError>, T)
    where
        F: Future<Output = T>,
    {
        let (src, cameras) = (&mut self.src, &mut self.cameras);
        tokio::join!(src.next(), async {
            let wire = cameras.recv().await.expect("a connection");
            script(Camera::new(wire)).await
        })
    }

    /// A connection whose handshake succeeds, after its `Connected`.
    pub(crate) async fn connect(&mut self) -> Camera {
        let (item, camera) = self
            .with_camera(|mut c| async move {
                c.accept().await;
                c
            })
            .await;
        assert!(
            matches!(item, Ok(SourceItem::Connected { .. })),
            "{item:?} {:?}",
            self.src.last_error()
        );
        camera
    }

    pub(crate) async fn item(&mut self) -> SourceItem {
        self.src.next().await.expect("an item")
    }

    pub(crate) fn now(&self) -> Arrival {
        let ms = self.time.ms();
        Arrival {
            wall: UnixMs::new(
                self.time.wall_base.load(Ordering::SeqCst) + i64::try_from(ms).expect("ms"),
            )
            .expect("wall"),
            mono: MonoMs::from_millis(ms),
        }
    }

    pub(crate) fn dials(&self) -> usize {
        self.net.dials.load(Ordering::SeqCst)
    }

    pub(crate) fn requests(&self) -> usize {
        self.net.requests.load(Ordering::SeqCst)
    }

    pub(crate) fn set_policy(&self, policy: Policy) {
        *self.net.policy.lock().expect("policy") = policy;
    }
}

pub(crate) fn motion(on: bool, at: Arrival) -> SourceItem {
    SourceItem::Signal(RawSignal::new(
        cam(),
        EventKind::Motion,
        EventSource::Cgi,
        if on {
            SignalState::Active
        } else {
            SignalState::Inactive
        },
        at,
    ))
}

pub(crate) fn lost(at: Arrival) -> SourceItem {
    SourceItem::Lost {
        camera: cam(),
        source: EventSource::Cgi,
        at,
    }
}

pub(crate) async fn advance(ms: u64) {
    tokio::time::advance(Duration::from_millis(ms)).await;
}

/// Runs the source for `secs` against a camera that treats every connection with `script`.
/// Returns when each connection was made and the error that ended the source, if one did. Items
/// are read and dropped.
pub(crate) async fn run<F: Future<Output = ()>>(
    r: &mut Rig,
    secs: u64,
    script: impl Fn(Camera) -> F,
) -> (Vec<u64>, Option<SourceError>) {
    let time = r.time.clone();
    let (src, cameras) = r.parts();
    let mut at = Vec::new();
    let ended = {
        let camera = async {
            loop {
                let wire = cameras.recv().await.expect("a connection");
                at.push(time.ms());
                script(Camera::new(wire)).await;
            }
        };
        let source = async {
            loop {
                if let Err(e) = src.next().await {
                    return e;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(secs), async {
            tokio::select! {
                e = source => e,
                () = camera => unreachable!(),
            }
        })
        .await
        .ok()
    };
    (at, ended)
}
