//! The event service through `run` (#315): a fake ONVIF camera on loopback feeding the real
//! `PullPointSource`, the real engine, the real index in a temporary state directory and the real
//! router, with a hand-written WebSocket client on a loopback socket. Synthetic data only; no
//! camera, no vault, no network beyond 127.0.0.1.
//!
//! The camera and the index are real, so these tests wait on **conditions** (a frame, a row) with a
//! generous hang guard, never on a sleep that has to be long enough; the timing of the engine
//! itself (R7 with a stalling and a failing store, at paused time) is in `events::tests`.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use serde_json::Value;
use wardenlens_core::events::{
    Arrival, EndReason, EventId, EventSource, SignalSource, SourceError, SourceItem,
};
use wardenlens_core::time::{Clock, Timestamp};
use wardenlens_ingest::{InstantClock, SplitMixJitter};
use wardenlens_onvif::{OnvifClient, PullPointSource};

use super::super::events::EventInput;
use super::*;

/// A hang guard for waits on conditions; nothing waits this long when the code is right.
const GUARD: Duration = Duration::from_secs(30);

// ---- the injected wall clock ----------------------------------------------------------------

#[derive(Clone)]
struct Wall(Arc<AtomicI64>);

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

// ---- a fake ONVIF camera --------------------------------------------------------------------

const NS: &str = r#"xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tns1="http://www.onvif.org/ver10/topics""#;

fn envelope(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><env:Envelope {NS}><env:Body>{body}</env:Body></env:Envelope>"#
    )
}

fn motion_note(value: &str) -> String {
    format!(
        "<wsnt:NotificationMessage><wsnt:Topic Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\">tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic>\
         <wsnt:Message><tt:Message UtcTime=\"2001-02-03T04:05:06Z\" PropertyOperation=\"Changed\"><tt:Source><tt:SimpleItem Name=\"Rule\" Value=\"r\"/></tt:Source>\
         <tt:Data><tt:SimpleItem Name=\"IsMotion\" Value=\"{value}\"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

fn pull_reply(notes: &str) -> String {
    envelope(&format!(
        "<tev:PullMessagesResponse><tev:CurrentTime>2001-02-03T04:05:06Z</tev:CurrentTime><tev:TerminationTime>2001-02-03T04:06:06Z</tev:TerminationTime>{notes}</tev:PullMessagesResponse>"
    ))
}

struct FakeCamera {
    port: u16,
    /// What the next `PullMessages` request is answered with; the request waits until it exists.
    pulls: mpsc::UnboundedSender<String>,
    creates: Arc<AtomicUsize>,
}

async fn fake_camera() -> FakeCamera {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (pulls, rx) = mpsc::unbounded_channel::<String>();
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    let creates = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&creates);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let (rx, seen) = (Arc::clone(&rx), Arc::clone(&seen));
            tokio::spawn(async move {
                let request = read_request(&mut stream).await;
                let body = if request.contains("CreatePullPointSubscriptionRequest") {
                    seen.fetch_add(1, Ordering::SeqCst);
                    envelope(&format!(
                        "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>http://127.0.0.1:{port}/sub-1?Idx=3</wsa:Address></tev:SubscriptionReference></tev:CreatePullPointSubscriptionResponse>"
                    ))
                } else if request.contains("PullMessagesRequest") {
                    match rx.lock().await.recv().await {
                        Some(reply) => reply,
                        None => return,
                    }
                } else {
                    envelope(
                        "<wsnt:RenewResponse><wsnt:TerminationTime>2001-02-03T04:06:06Z</wsnt:TerminationTime></wsnt:RenewResponse>",
                    )
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    FakeCamera {
        port,
        pulls,
        creates,
    }
}

async fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return String::from_utf8_lossy(&buf).into_owned();
        }
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some(end) = text.find("\r\n\r\n") {
            let len = text[..end]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if buf.len() >= end + 4 + len {
                return text;
            }
        }
    }
}

// ---- a hand-written WebSocket client on a loopback socket -------------------------------------

struct Ws {
    io: TcpStream,
    buf: Vec<u8>,
}

impl Ws {
    async fn connect(addr: SocketAddr, token: &str) -> Self {
        let mut io = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /api/v1/events/ws HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nAuthorization: Bearer {token}\r\n\r\n"
        );
        io.write_all(req.as_bytes()).await.unwrap();
        let mut ws = Self {
            io,
            buf: Vec::new(),
        };
        loop {
            if let Some(end) = ws.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = ws.buf.drain(..end + 4).collect();
                let head = String::from_utf8(head).unwrap();
                assert!(head.starts_with("HTTP/1.1 101"), "{head}");
                return ws;
            }
            assert!(ws.fill().await, "closed before the handshake reply");
        }
    }

    async fn fill(&mut self) -> bool {
        let mut chunk = [0_u8; 4096];
        let read = tokio::time::timeout(GUARD, self.io.read(&mut chunk))
            .await
            .unwrap_or_else(|e| panic!("the server sent nothing for {GUARD:?}: {e}"));
        match read {
            Ok(n) if n > 0 => {
                self.buf.extend_from_slice(&chunk[..n]);
                true
            }
            _ => false,
        }
    }

    /// The next text frame as JSON; control frames are skipped.
    async fn json(&mut self) -> Value {
        loop {
            if self.buf.len() >= 2 {
                let (op, len, head) = match self.buf[1] & 0x7f {
                    126 if self.buf.len() >= 4 => (
                        self.buf[0] & 0x0f,
                        usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]])),
                        4,
                    ),
                    126 | 127 => (0, usize::MAX, 0),
                    n => (self.buf[0] & 0x0f, usize::from(n), 2),
                };
                if len != usize::MAX && self.buf.len() >= head + len {
                    let payload: Vec<u8> = self.buf.drain(..head + len).skip(head).collect();
                    if op == 1 {
                        return serde_json::from_slice(&payload).unwrap();
                    }
                    continue;
                }
            }
            assert!(self.fill().await, "the socket closed");
        }
    }

    /// Reads until a message of `kind`; returns it.
    async fn until(&mut self, kind: &str) -> Value {
        loop {
            let m = self.json().await;
            if m["type"] == kind {
                return m;
            }
        }
    }
}

// ---- sources the tests script -----------------------------------------------------------------

/// A source the test drives by hand.
struct Scripted(mpsc::UnboundedReceiver<Result<SourceItem, SourceError>>);

impl SignalSource for Scripted {
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        match self.0.recv().await {
            Some(r) => r,
            None => std::future::pending().await,
        }
    }
}

/// A source that fails for good at once, and one that panics: neither may touch a camera.
enum Failing {
    Refused,
    Panics,
}

impl SignalSource for Failing {
    fn next(&mut self) -> impl Future<Output = Result<SourceItem, SourceError>> + Send {
        match self {
            Self::Refused => std::future::ready(Err(SourceError::CredentialsRefused)),
            Self::Panics => panic!("a source that panics (synthetic)"),
        }
    }
}

fn events_of<E>(
    mono: InstantClock,
    wall: &Arc<AtomicI64>,
    sources: Vec<(&str, E)>,
) -> EventInputs<E> {
    let wall = Arc::clone(wall);
    EventInputs::new(
        mono,
        sources
            .into_iter()
            .map(|(camera, source)| EventInput {
                camera: CameraId::new(camera).unwrap(),
                channel: EventSource::Onvif,
                source,
            })
            .collect(),
    )
    .with_wall(move || Timestamp::from_unix_millis(wall.load(Ordering::SeqCst)))
}

async fn start_events<E: SignalSource + Send + 'static>(
    site: &Site,
    cameras: Vec<CameraInput<Fake>>,
    events: EventInputs<E>,
) -> Running_ {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    site.start_events(cameras, events, quick(), listener, addr, StatvfsUsage)
}

/// Acceptance 1 (R7): a motion notification from the camera is an event row and a WebSocket
/// message, and both carry the arrival stamp of the injected clock, which has not moved: the
/// notification is visible 0 ms after it arrived, inside the 2 s of R7.
#[tokio::test(flavor = "multi_thread")]
async fn a_motion_notification_is_an_event_row_and_a_websocket_message_inside_two_seconds() {
    let site = Site::new();
    let camera = fake_camera().await;
    let wall = Arc::new(AtomicI64::new(now_ms()));
    let mono = InstantClock::new();
    let source = PullPointSource::new(
        OnvifClient::new(
            Host::new("127.0.0.1").unwrap(),
            NonZeroU16::new(camera.port).unwrap(),
            None,
        ),
        CameraId::new("cam-ev").unwrap(),
        Wall(Arc::clone(&wall)),
        mono,
        SplitMixJitter::new(1),
    );
    let svc = start_events(
        &site,
        Vec::new(),
        events_of(mono, &wall, vec![("cam-ev", source)]),
    )
    .await;
    let mut ws = Ws::connect(svc.addr, &svc.token).await;
    let snapshot = ws.until("snapshot").await;
    assert_eq!(snapshot["events"].as_array().unwrap().len(), 0);

    let arrival = wall.load(Ordering::SeqCst);
    camera.pulls.send(pull_reply(&motion_note("true"))).unwrap();
    let message = ws.until("event").await;
    assert_eq!(message["change"], "opened");
    assert_eq!(message["event"]["camera"], "cam-ev");
    assert_eq!(message["event"]["kind"], "motion");
    assert_eq!(message["event"]["sources"], serde_json::json!(["onvif"]));
    assert_eq!(
        message["event"]["started_at"], arrival,
        "stamped on arrival"
    );
    let seen_at = wall.load(Ordering::SeqCst);
    assert!(
        seen_at - arrival < 2_000,
        "R7: the message was out {} ms after the arrival on the injected clock",
        seen_at - arrival
    );
    assert!(
        camera.creates.load(Ordering::SeqCst) >= 1,
        "a subscription was created"
    );

    // The row: listed by the events route as an open event with the same id.
    let id = message["event"]["id"].clone();
    eventually("the row is in the index", || async {
        let (status, body) = svc.get("/api/v1/events?camera=cam-ev").await;
        status == 200
            && body["events"]
                .as_array()
                .is_some_and(|e| e.len() == 1 && e[0]["id"] == id && e[0]["ended_at"].is_null())
    })
    .await;

    // And the recap, which answered 503 before the lister was wired, now answers from the store.
    let (status, _) = svc.get("/api/v1/cameras/cam-ev/recap").await;
    assert_ne!(status, 503, "the recap has its event lister");
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}

/// Acceptance 3: a source that fails (permanently, or by panicking) never changes the recording
/// or the live state of the camera it belongs to.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_event_source_never_changes_recording_or_live_state() {
    for failing in [Failing::Refused, Failing::Panics] {
        let site = Site::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let probe: LiveProbe = Arc::default();
        let tuning = Tuning {
            live_probe: Some(Arc::clone(&probe)),
            ..quick()
        };
        let wall = Arc::new(AtomicI64::new(now_ms()));
        let events = events_of(InstantClock::new(), &wall, vec![("cam-ok", failing)]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let svc = site.start_events(
            vec![CameraInput {
                camera: camera("cam-ok", "192.0.2.10"),
                source: Fake::Live(Some(rx)),
                sub: None,
            }],
            events,
            tuning,
            listener,
            addr,
            StatvfsUsage,
        );
        for f in frames(0, 22, now_ms() - 3_600_000) {
            tx.send(f).unwrap();
        }
        // The same checks as the plain recording test: two segments, and the camera streams.
        eventually("two segments are listed", || async {
            let (status, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
            status == 200 && body["segments"].as_array().is_some_and(|s| s.len() == 2)
        })
        .await;
        eventually("cam-ok is streaming", || async {
            let (_, c) = svc.get("/api/v1/cameras/cam-ok").await;
            c["connection"]["state"] == "streaming"
        })
        .await;
        let hubs = probe.lock().unwrap().clone();
        assert_eq!(hubs.len(), 1);
        assert!(hubs[0].closed_reason().is_none(), "the live hub is open");
        let (took, result) = svc.shutdown().await;
        result.unwrap();
        assert!(took < Duration::from_secs(10));
    }
}

/// Acceptance 4: a shutdown with an event open closes it as `restart` (truncated) and persists it
/// before the service returns, that is before the index closes: a fresh open of the file sees the
/// event closed, not open.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_closes_open_events_as_truncated_before_the_index_closes() {
    let site = Site::new();
    let (feed, source) = mpsc::unbounded_channel();
    let wall = Arc::new(AtomicI64::new(now_ms()));
    let mono = InstantClock::new();
    let svc = start_events(
        &site,
        Vec::new(),
        events_of(mono, &wall, vec![("cam-ev", Scripted(source))]),
    )
    .await;
    let mut ws = Ws::connect(svc.addr, &svc.token).await;
    ws.until("snapshot").await;
    let at = Arrival {
        wall: wardenlens_core::time::UnixMs::new(wall.load(Ordering::SeqCst)).unwrap(),
        mono: wardenlens_core::time::MonotonicClock::now(&mono),
    };
    feed.send(Ok(SourceItem::Signal(
        wardenlens_core::events::RawSignal::new(
            CameraId::new("cam-ev").unwrap(),
            wardenlens_core::events::EventKind::Motion,
            EventSource::Onvif,
            wardenlens_core::events::SignalState::Active,
            at,
        ),
    )))
    .unwrap();
    let opened = ws.until("event").await;
    let id = opened["event"]["id"].as_u64().unwrap();
    eventually("the open row is stored", || async {
        let (_, body) = svc.get("/api/v1/events?camera=cam-ev").await;
        body["events"].as_array().is_some_and(|e| e.len() == 1)
    })
    .await;

    let (_, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);

    // `run` has returned: its index is closed. Open the file afresh.
    let index = Index::open(site.config.database_path()).unwrap();
    let event = index.get_event(EventId::new(id).unwrap()).unwrap().unwrap();
    assert!(!event.is_open(), "closed before the index closed");
    assert_eq!(event.end_reason(), Some(EndReason::Restart));
    assert!(event.truncated());
}

/// With a source that never starts and a store that works, `GET /api/v1/events` answers and is
/// empty (it answered 503 while the route had no port).
#[tokio::test(flavor = "multi_thread")]
async fn the_events_route_answers_with_the_store_even_with_no_sources() {
    let site = Site::new();
    let svc = start_events(
        &site,
        Vec::new(),
        EventInputs::new(InstantClock::new(), Vec::<EventInput<Scripted>>::new()),
    )
    .await;
    let (status, body) = svc.get("/api/v1/events").await;
    assert_eq!(status, 200);
    assert_eq!(body["events"].as_array().unwrap().len(), 0);
    let (_, result) = svc.shutdown().await;
    result.unwrap();
}

// ---- the event service inside `shut_down` -----------------------------------------------------

/// A store whose writes never answer, or that takes them and forgets them.
struct Slow {
    stalls: bool,
}

impl wardenlens_core::events::EventStore for Slow {
    type Error = super::super::index::EventStoreError;

    fn apply(
        &self,
        _t: &wardenlens_core::events::Transition,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let stalls = self.stalls;
        async move {
            if stalls {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    }

    fn touch(
        &self,
        _ids: &[EventId],
        _at: wardenlens_core::time::UnixMs,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        std::future::ready(Ok(()))
    }

    fn recover_open(
        &self,
        _now: wardenlens_core::time::UnixMs,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send {
        std::future::ready(Ok(0))
    }

    fn sweep_orphans(
        &self,
        _keep: &[EventId],
        _now: wardenlens_core::time::UnixMs,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send {
        std::future::ready(Ok(0))
    }

    fn next_id(&self) -> impl Future<Output = Result<EventId, Self::Error>> + Send {
        std::future::ready(Ok(EventId::new(1).unwrap()))
    }

    fn prune(
        &self,
        _policy: &wardenlens_core::events::PrunePolicy,
        _now: wardenlens_core::time::UnixMs,
    ) -> impl Future<Output = Result<wardenlens_core::events::PruneReport, Self::Error>> + Send
    {
        std::future::ready(Ok(wardenlens_core::events::PruneReport::default()))
    }
}

/// `shut_down` waits for the event service inside the one deadline and reports it when it overruns
/// (here: a store that never answers, so the drain of the last events cannot finish), and reports
/// success when it stops in time.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_reports_an_event_service_that_overruns_the_deadline() {
    for (stalls, clean) in [(true, false), (false, true)] {
        let site = Site::new();
        let (feed, source) = mpsc::unbounded_channel();
        let hub = Arc::new(events::Hub::new());
        let mut watching = wardenlens_core::events::EventSubscribe::subscribe(hub.as_ref());
        let (snapshots_tx, snapshots) =
            watch::channel(wardenlens_core::storage::StorageSnapshot::initial());
        let wall = Arc::new(AtomicI64::new(now_ms()));
        let mono = InstantClock::new();
        let service = events::Service::start(
            Arc::new(Slow { stalls }),
            Arc::clone(&hub),
            events_of(mono, &wall, vec![("cam-ev", Scripted(source))]),
            snapshots,
            events::Tuning::default(),
        );
        let at = Arrival {
            wall: wardenlens_core::time::UnixMs::new(wall.load(Ordering::SeqCst)).unwrap(),
            mono: wardenlens_core::time::MonotonicClock::now(&mono),
        };
        feed.send(Ok(SourceItem::Signal(
            wardenlens_core::events::RawSignal::new(
                CameraId::new("cam-ev").unwrap(),
                wardenlens_core::events::EventKind::Motion,
                EventSource::Onvif,
                wardenlens_core::events::SignalState::Active,
                at,
            ),
        )))
        .unwrap();
        wardenlens_core::events::EventFeed::recv(&mut watching.feed)
            .await
            .unwrap();
        let storage = storage_task::spawn(
            storage::looper(&site),
            Duration::from_secs(3600),
            snapshots_tx,
            wall_now,
        )
        .unwrap();
        let parts = Parts {
            running: Vec::new(),
            events: service,
            storage,
            http: tokio::spawn(async {}),
            stop_http: CancelToken::new(),
            cancel: CancelToken::new(),
        };
        let started = std::time::Instant::now();
        let result = shut_down(
            parts,
            Duration::from_millis(500),
            &ConnectionStats::default(),
        )
        .await;
        assert_eq!(result.is_ok(), clean, "stalls={stalls}: {result:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
