//! The rig: a fake connector that hands the test the camera's end of an in-memory pipe, a fake
//! camera built from the codec, and clocks that follow the paused `tokio` clock.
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
use wardenlens_baichuan::{
    BaichuanSource, FrameParse, Header, LongClass, Nonce, Opened, Protection, Session, ShortClass,
    Stage, Tag, Target, Variant, aes_key, parse_frame,
};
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

// The synthetic inputs of note 9.3.
pub(crate) const USER: &str = "wl-user";
pub(crate) const PASSWORD: &str = "correct horse";
pub(crate) const NONCE: &str = "WLTESTNONCE00001";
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
    fn credential(
        &self,
        camera: &CameraId,
    ) -> impl Future<Output = Result<Option<Credential>, VaultError>> + Send {
        assert_eq!(camera.as_str(), "cam-a");
        std::future::ready(match *self.0.lock().expect("vault") {
            Vault::Has => Ok(Some(Credential::new(
                USER,
                SecretString::from(PASSWORD.to_owned()),
            ))),
            Vault::Empty => Ok(None),
            Vault::Broken => Err(VaultError),
        })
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
        assert_eq!((request.host.expose().as_str(), request.port), (HOST, 9000));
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

/// A request the camera read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) id: u32,
    pub(crate) channel: u8,
    pub(crate) tag: Tag,
}

/// The camera's end of one connection.
pub(crate) struct Camera {
    pub(crate) wire: DuplexStream,
    pub(crate) level: u8,
    session: Session,
    buf: Vec<u8>,
    /// Every byte the source sent on this connection.
    pub(crate) received: Vec<u8>,
}

pub(crate) fn long(id: u32, status: u16, channel: u8, tag: Tag, len: usize) -> Header {
    Header {
        msg_id: id,
        body_len: u32::try_from(len).expect("length"),
        channel,
        tag,
        variant: Variant::Long {
            class: LongClass::Camera,
            status,
            payload_offset: 0,
        },
    }
}

pub(crate) fn xml(inner: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n{inner}</body>\n")
}

/// A message 33 body: one event per `(channelId, status, AItype)`.
pub(crate) fn alarm(events: &[(u16, &str, &str)]) -> String {
    let mut list = String::new();
    for (channel, status, ai) in events {
        for part in [
            "<AlarmEvent version=\"1.1\">\n<channelId>",
            &channel.to_string(),
            "</channelId>\n<status>",
            status,
            "</status>\n<AItype>",
            ai,
            "</AItype>\n<recording>0</recording>\n<timeStamp>0</timeStamp>\n</AlarmEvent>\n",
        ] {
            list.push_str(part);
        }
    }
    xml(&format!(
        "<AlarmEventList version=\"1.1\">\n{list}</AlarmEventList>\n"
    ))
}

impl Camera {
    pub(crate) fn over(wire: DuplexStream, level: u8) -> Self {
        Self::new(wire, level)
    }

    fn new(wire: DuplexStream, level: u8) -> Self {
        let nonce = Nonce::new(NONCE).expect("nonce");
        let session = match level {
            0x00 => Session::new(Protection::None),
            0x01 => Session::new(Protection::Xor),
            _ => Session::new(Protection::Aes).with_key(aes_key(&nonce, PASSWORD)),
        };
        Self {
            wire,
            level,
            session,
            buf: Vec::new(),
            received: Vec::new(),
        }
    }

    /// The next request and its opened body, or `None` when the source closed the connection.
    pub(crate) async fn try_read(&mut self) -> Option<(Request, Vec<u8>)> {
        loop {
            if let FrameParse::Frame { frame, consumed } =
                parse_frame(&self.buf, Stage::PostLogin).expect("a valid request")
            {
                let request = Request {
                    id: frame.header.msg_id,
                    channel: frame.header.channel,
                    tag: frame.header.tag,
                };
                let body = match frame.open(&self.session).expect("a readable request") {
                    Opened::Body(b) => b.payload,
                    Opened::Skipped(id) => panic!("message {id} is outside the subset"),
                };
                self.buf.drain(..consumed);
                return Some((request, body));
            }
            let mut chunk = [0_u8; 1024];
            match self.wire.read(&mut chunk).await {
                Ok(n) if n > 0 => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    self.received.extend_from_slice(&chunk[..n]);
                }
                _ => return None,
            }
        }
    }

    pub(crate) async fn read(&mut self, id: u32) -> Request {
        let (request, _) = self.try_read().await.expect("a request, not a close");
        assert_eq!(request.id, id);
        request
    }

    /// Waits until the source has closed its end.
    pub(crate) async fn closed(&mut self) {
        assert_eq!(self.try_read().await, None, "expected a close");
    }

    pub(crate) async fn send(&mut self, bytes: &[u8]) {
        self.wire.write_all(bytes).await.expect("the source reads");
    }

    pub(crate) fn frame(&self, header: Header, body: &str) -> Vec<u8> {
        let mut out = header.to_bytes();
        if !body.is_empty() {
            let cipher = self
                .session
                .cipher_for(header.msg_id, header.channel)
                .expect("cipher");
            out.extend(cipher.seal(body.as_bytes()).expect("sealed"));
        }
        out
    }

    /// A push: message 33, class `00 00`, status 200, no echoed number (note 7.3).
    pub(crate) fn push(&self, events: &[(u16, &str, &str)]) -> Vec<u8> {
        let body = alarm(events);
        self.frame(long(33, 200, 0, Tag::default(), body.len()), &body)
    }

    pub(crate) async fn motion(&mut self, on: bool) {
        let push = self.push(&[(0, if on { "MD" } else { "none" }, "none")]);
        self.send(&push).await;
    }

    pub(crate) async fn reply(&mut self, to: Request, status: u16) {
        let header = long(to.id, status, to.channel, to.tag, 0);
        self.send(&header.to_bytes()).await;
    }

    pub(crate) fn nonce_frame(&self, to: Request, nonce: &str) -> Vec<u8> {
        let body = xml(&format!(
            "<Encryption version=\"1.1\">\n<type>md5</type>\n<nonce>{nonce}</nonce>\n</Encryption>\n"
        ));
        let header = Header {
            msg_id: 1,
            body_len: u32::try_from(body.len()).expect("length"),
            channel: to.channel,
            tag: to.tag,
            variant: Variant::Short {
                class: ShortClass::NonceReply,
                level: self.level,
                marker: 0xdd,
            },
        };
        self.frame(header, &body)
    }

    /// Up to the login request, which it returns unanswered.
    pub(crate) async fn until_login(&mut self) -> (Request, Vec<u8>) {
        let nonce = self.read(1).await;
        let reply = self.nonce_frame(nonce, NONCE);
        self.send(&reply).await;
        self.try_read().await.expect("a login")
    }

    /// Up to the subscribe request, which it returns unanswered.
    pub(crate) async fn until_subscribe(&mut self) -> Request {
        let (login, _) = self.until_login().await;
        let body = xml("<DeviceInfo version=\"1.1\">\n</DeviceInfo>\n");
        let reply = self.frame(long(1, 200, login.channel, login.tag, body.len()), &body);
        self.send(&reply).await;
        self.read(31).await
    }

    pub(crate) async fn accept_all(&mut self) {
        let subscribe = self.until_subscribe().await;
        self.reply(subscribe, 200).await;
    }
}

// ---- the rig ----

pub(crate) type Source = BaichuanSource<Dialer, Creds, WallTime, Time, Zero>;

pub(crate) struct Rig {
    pub(crate) src: Source,
    pub(crate) net: Arc<Net>,
    pub(crate) time: Time,
    pub(crate) vault: Arc<Mutex<Vault>>,
    pub(crate) level: u8,
    cameras: mpsc::UnboundedReceiver<DuplexStream>,
}

pub(crate) fn cam() -> CameraId {
    CameraId::new("cam-a").expect("id")
}

pub(crate) fn target() -> Target {
    Target {
        camera: cam(),
        host: Host::new(HOST).expect("host"),
        port: std::num::NonZeroU16::new(9000).expect("port"),
        channel: 0,
    }
}

pub(crate) fn rig() -> Rig {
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
        src: BaichuanSource::new(
            target(),
            Dialer(net.clone()),
            Creds(vault.clone()),
            WallTime(time.clone()),
            time.clone(),
            Zero,
        ),
        net,
        time,
        vault,
        level: 0x12,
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
        let level = self.level;
        let (src, cameras) = (&mut self.src, &mut self.cameras);
        tokio::join!(src.next(), async {
            let wire = cameras.recv().await.expect("a connection");
            script(Camera::new(wire, level)).await
        })
    }

    /// A connection whose handshake succeeds, after its `Connected`.
    pub(crate) async fn connect(&mut self) -> Camera {
        let (item, camera) = self
            .with_camera(|mut c| async move {
                c.accept_all().await;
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
        EventSource::Baichuan,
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
        source: EventSource::Baichuan,
        at,
    }
}

pub(crate) async fn advance(ms: u64) {
    tokio::time::advance(Duration::from_millis(ms)).await;
}
