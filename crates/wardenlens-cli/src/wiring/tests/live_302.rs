//! #302: the sub-stream session, the live hub and the live route wired in `run` (ADR 0008 sections 1, 4
//! and 8; ADR 0002 section 1). Fake sources, temporary volumes, loopback sockets only.
//!
//! * the main stream's recording is byte-identical whatever live does (no sub stream, a sub stream, a
//!   stalled or a draining subscriber), and the sub stream is never recorded;
//! * a camera without a sub path runs main only and logs once;
//! * a failing sub session never touches the main stream's link state or recording;
//! * shutdown stops sub sessions inside the existing deadline;
//! * a request through the real accept loop carries the `ConnectionControl` extension, so the live route
//!   is always budgeted per connection (R9);
//! * the client classifier comes from `live.local_networks` and `api.trusted_proxies`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::body::Body as AxumBody;
use axum::http::Request;
use hyper_util::rt::{TokioExecutor, TokioIo};
use wardenlens_core::live::ClientClass::{Local, Remote};
use wardenlens_core::live::{LiveSource, Mode, Stream};
use wardenlens_live::HubItem;

use super::super::ui::tests::Capture;
use super::*;

/// An hour ago: recent enough that the storage loop leaves the segments in the hot tier. The recorded bytes
/// depend on the frames' offsets only, so two runs can be compared by content.
fn base() -> i64 {
    now_ms() - 3_600_000
}
/// Hang guard (TEST-5): far above host load, never a measurement.
const GUARD: Duration = Duration::from_secs(30);

/// What a fake sub session does.
enum Script {
    /// Frames pushed by the test.
    Frames(Option<mpsc::UnboundedReceiver<Frame>>),
    /// `open` fails every time.
    Fails,
    /// `open` never completes.
    Hangs,
    /// `open` blocks its worker thread for this long and so cannot see the stop (a stalled driver).
    Blocks(Duration),
    /// Delivers these frames, then the stream fails.
    ErrAfter(VecDeque<Frame>),
}

/// A source with counters: how many times it was opened, how many frames its streams delivered, and whether it
/// was dropped (its supervisor ended and released it).
struct Src {
    script: Script,
    opens: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

struct Counters {
    opens: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

impl Src {
    fn new(script: Script) -> (Self, Counters) {
        let opens = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        (
            Self {
                script,
                opens: Arc::clone(&opens),
                dropped: Arc::clone(&dropped),
            },
            Counters { opens, dropped },
        )
    }

    fn live(rx: mpsc::UnboundedReceiver<Frame>) -> Self {
        Self::new(Script::Frames(Some(rx))).0
    }
}

impl Drop for Src {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

enum SrcStream {
    Live(FakeStream),
    Err(VecDeque<Frame>),
}

impl FrameSource for SrcStream {
    async fn next_frame(&mut self) -> Result<Option<Frame>, IngestError> {
        match self {
            Self::Live(s) => s.next_frame().await,
            Self::Err(q) => q
                .pop_front()
                .map_or(Err(IngestError::OpenFailed), |f| Ok(Some(f))),
        }
    }
}

impl StreamSource for Src {
    type Stream = SrcStream;

    fn open(
        &mut self,
        _idle: Duration,
    ) -> impl Future<Output = Result<SrcStream, IngestError>> + Send {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let out = match &mut self.script {
            Script::Frames(rx) => Some(
                rx.take()
                    .map(|rx| SrcStream::Live(FakeStream(VecDeque::new(), rx)))
                    .ok_or(IngestError::OpenFailed),
            ),
            Script::Fails => Some(Err(IngestError::OpenFailed)),
            Script::Hangs => None,
            Script::Blocks(d) => {
                std::thread::sleep(*d);
                Some(Err(IngestError::OpenFailed))
            }
            Script::ErrAfter(q) => Some(Ok(SrcStream::Err(std::mem::take(q)))),
        };
        async move {
            match out {
                Some(r) => r,
                None => std::future::pending().await,
            }
        }
    }
}

fn camera_with_sub(id: &str) -> Camera {
    Camera::new(
        CameraId::new(id).unwrap(),
        DisplayName::new("Test camera").unwrap(),
        ModelRef::new("acme", "c1").unwrap(),
        Host::new("192.0.2.10").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(
            RtspPath::new("/stream1").unwrap(),
            Some(RtspPath::new("/stream2").unwrap()),
        ),
    )
}

/// Every file of the hot tier by relative path with its bytes, but the lock file.
fn hot_snapshot(site: &Site) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![site.hot()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().is_some_and(|n| n != ".wardenlens.lock") {
                let rel = p.strip_prefix(site.hot()).unwrap().display().to_string();
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// What a test does with the live side while the camera records.
#[derive(Clone, Copy, Debug)]
enum Viewer {
    /// Nobody watches.
    None,
    /// A subscriber of the main hub and of the sub hub that never reads.
    Stalled,
    /// A subscriber of each hub that reads everything as fast as it can.
    Draining,
}

/// Records 21 synthetic frames of `cam-ok` and returns the hot tier's files after a clean shutdown.
/// `sub` gives the camera a sub stream that delivers 30 other frames (never recorded).
async fn recorded(sub: bool, viewer: Viewer) -> BTreeMap<String, Vec<u8>> {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub_tx, sub_rx) = mpsc::unbounded_channel();
    let probe: super::super::LiveProbe = Arc::default();
    let sub_probe: super::super::LiveProbe = Arc::default();
    let mut tuning = quick();
    tuning.live_probe = Some(Arc::clone(&probe));
    tuning.sub_probe = Some(Arc::clone(&sub_probe));
    let input = CameraInput {
        camera: if sub {
            camera_with_sub("cam-ok")
        } else {
            camera("cam-ok", "192.0.2.10")
        },
        source: Src::live(rx),
        sub: sub.then(|| Src::live(sub_rx)),
    };
    let svc = site.start(vec![input], tuning).await;
    eventually("the hubs exist", || async {
        !probe.lock().unwrap().is_empty() && (!sub || !sub_probe.lock().unwrap().is_empty())
    })
    .await;
    let id = CameraId::new("cam-ok").unwrap();
    let mut watchers = Vec::new();
    let hubs = [
        (probe.lock().unwrap().first().cloned(), Stream::Main),
        (sub_probe.lock().unwrap().first().cloned(), Stream::Sub),
    ];
    for (hub, stream) in hubs {
        let Some(hub) = hub else { continue };
        let id = id.clone();
        match viewer {
            Viewer::None => {}
            Viewer::Stalled => watchers.push(tokio::spawn(async move {
                let held = LiveSource::subscribe(&hub, &id, stream, Mode::All).await;
                std::future::pending::<()>().await;
                drop(held);
            })),
            Viewer::Draining => watchers.push(tokio::spawn(async move {
                let Ok(mut s) = LiveSource::subscribe(&hub, &id, stream, Mode::All).await else {
                    return;
                };
                while !matches!(
                    wardenlens_core::live::LiveSubscription::next(&mut s).await,
                    wardenlens_core::live::LiveItem::End(_)
                ) {}
            })),
        }
    }
    // 21 main frames: the 10 s target closes a segment at frames 10 and 20 is a keyframe that opens a third.
    for f in frames(0, 21, base()) {
        tx.send(f).unwrap();
    }
    if sub {
        // Other frames, a different count and other times: if they were recorded the files would differ.
        for f in frames(0, 30, base() + 500) {
            sub_tx.send(f).unwrap();
        }
    }
    eventually("two segments closed and the third is open", || async {
        let (status, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
        status == 200
            && body["segments"].as_array().is_some_and(|s| s.len() == 2)
            && site.files(".part") == 1
    })
    .await;
    let (took, result) = svc.shutdown().await;
    result.unwrap();
    assert!(took < Duration::from_secs(10), "stopped in {took:?}");
    for w in watchers {
        w.abort();
    }
    hot_snapshot(&site)
}

/// Criterion 1: the recorder gets every frame whatever live does. The baseline has no sub stream and no
/// viewer; each other case adds a sub stream with its own frames, a stalled viewer or a draining one.
#[tokio::test(flavor = "multi_thread")]
async fn the_main_recording_is_byte_identical_with_and_without_live_viewers_and_a_sub_stream() {
    let baseline = recorded(false, Viewer::None).await;
    let mp4s = baseline
        .keys()
        .filter(|k| {
            std::path::Path::new(k)
                .extension()
                .is_some_and(|e| e == "mp4")
        })
        .count();
    assert_eq!(
        mp4s, 3,
        "the baseline recorded three segments: {baseline:?}"
    );
    assert!(baseline.values().all(|b| !b.is_empty()));
    for (sub, viewer) in [
        (false, Viewer::Stalled),
        (false, Viewer::Draining),
        (true, Viewer::None),
        (true, Viewer::Stalled),
        (true, Viewer::Draining),
    ] {
        let got = recorded(sub, viewer).await;
        let (want, have): (Vec<_>, Vec<_>) = (baseline.values().collect(), got.values().collect());
        assert_eq!(
            have.len(),
            want.len(),
            "sub = {sub}, viewer = {viewer:?}: the same files"
        );
        for (i, (w, h)) in want.iter().zip(&have).enumerate() {
            assert!(
                w == h,
                "sub = {sub}, viewer = {viewer:?}: file {i} differs from the baseline"
            );
        }
    }
}

/// Through the real wiring a sub stream's frames reach the sub hub and the main stream's reach the main hub,
/// each hub serving its own role (a joiner of the sub hub asking for the main stream is refused).
#[tokio::test(flavor = "multi_thread")]
async fn each_stream_reaches_its_own_hub() {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub_tx, sub_rx) = mpsc::unbounded_channel();
    let probe: super::super::LiveProbe = Arc::default();
    let sub_probe: super::super::LiveProbe = Arc::default();
    let mut tuning = quick();
    tuning.live_probe = Some(Arc::clone(&probe));
    tuning.sub_probe = Some(Arc::clone(&sub_probe));
    let svc = site
        .start(
            vec![CameraInput {
                camera: camera_with_sub("cam-ok"),
                source: Src::live(rx),
                sub: Some(Src::live(sub_rx)),
            }],
            tuning,
        )
        .await;
    for f in frames(0, 8, base()) {
        tx.send(f).unwrap();
    }
    for f in frames(0, 8, base()) {
        sub_tx.send(f).unwrap();
    }
    for (name, p) in [("main", &probe), ("sub", &sub_probe)] {
        eventually(&format!("the {name} hub serves a fragment"), || async {
            let hub = p.lock().unwrap().first().cloned();
            let Some(hub) = hub else { return false };
            let Ok(mut sub) = hub.subscribe() else {
                return false;
            };
            matches!(sub.try_next(), Some(HubItem::Fragment(_)))
        })
        .await;
    }
    assert_eq!(probe.lock().unwrap().len(), 1);
    assert_eq!(sub_probe.lock().unwrap().len(), 1);
    // The sub hub is the camera's sub stream: asking it for the main stream is `NoSuchStream`.
    let id = CameraId::new("cam-ok").unwrap();
    let hub = sub_probe.lock().unwrap().first().cloned().unwrap();
    assert!(matches!(
        LiveSource::subscribe(&hub, &id, Stream::Main, Mode::All).await,
        Err(wardenlens_core::live::LiveError::NoSuchStream)
    ));
    svc.shutdown().await.1.unwrap();
}

/// Criterion 2: a camera without a sub path runs main only and logs once (the camera with one does not log
/// it), and it still records.
#[tokio::test]
async fn a_camera_without_a_sub_path_runs_main_only_and_logs_once() {
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (_sub_tx, sub_rx) = mpsc::unbounded_channel();
    let sub_probe: super::super::LiveProbe = Arc::default();
    let mut tuning = quick();
    tuning.sub_probe = Some(Arc::clone(&sub_probe));
    let svc = site
        .start(
            vec![
                CameraInput {
                    camera: camera("cam-a", "192.0.2.10"),
                    source: Src::live(rx),
                    sub: None,
                },
                CameraInput {
                    camera: camera_with_sub("cam-b"),
                    source: Fake::Fails.into_src(),
                    sub: Some(Src::live(sub_rx)),
                },
            ],
            tuning,
        )
        .await;
    for f in frames(0, 3, base()) {
        tx.send(f).unwrap();
    }
    eventually("cam-a records", || async { site.files(".part") == 1 }).await;
    // One sub session started, for cam-b only.
    assert_eq!(sub_probe.lock().unwrap().len(), 1);
    svc.shutdown().await.1.unwrap();
    let log = capture.text();
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("no sub stream"))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("cam-a"), "{log}");
    assert!(!lines[0].contains("cam-b"), "{log}");
    assert!(!log.contains("192.0.2.10"), "no host in the log: {log}");
}

impl Fake {
    /// A failing or live `Fake` as the test source type.
    fn into_src(self) -> Src {
        match self {
            Self::Live(rx) => Src::new(Script::Frames(rx)).0,
            Self::Fails => Src::new(Script::Fails).0,
        }
    }
}

/// Criterion 3: whatever a sub session does wrong, the main stream's link state, failure record and recording
/// are untouched. Table over the ways a sub session fails.
#[tokio::test]
async fn a_failing_sub_session_never_affects_the_main_stream() {
    type Make = fn() -> (Script, bool);
    // (name, script, whether the session logs a failure the test waits for)
    let table: [(&str, Make); 3] = [
        ("open fails", || (Script::Fails, true)),
        ("open hangs", || (Script::Hangs, false)),
        ("the stream fails after frames", || {
            (Script::ErrAfter(frames(0, 3, base()).into()), true)
        }),
    ];
    for (name, make) in table {
        let capture = Capture::default();
        let _guard = tracing::subscriber::set_default(capture.subscriber());
        let site = Site::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let (script, logs) = make();
        let (sub, counters) = Src::new(script);
        let svc = site
            .start(
                vec![CameraInput {
                    camera: camera_with_sub("cam-ok"),
                    source: Src::live(rx),
                    sub: Some(sub),
                }],
                quick(),
            )
            .await;
        eventually(&format!("{name}: the sub session was tried"), || async {
            counters.opens.load(Ordering::SeqCst) >= 1
        })
        .await;
        if logs {
            eventually(&format!("{name}: the sub failure is logged"), || async {
                capture.text().contains("sub stream connection failed")
            })
            .await;
        }
        for f in frames(0, 21, base()) {
            tx.send(f).unwrap();
        }
        eventually(&format!("{name}: two segments closed"), || async {
            let (_, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
            body["segments"].as_array().is_some_and(|s| s.len() == 2)
        })
        .await;
        eventually(&format!("{name}: the main stream is streaming"), || async {
            let (_, c) = svc.get("/api/v1/cameras/cam-ok").await;
            c["connection"]["state"] == "streaming"
        })
        .await;
        let (_, c) = svc.get("/api/v1/cameras/cam-ok").await;
        assert_eq!(c["connection"]["attempts"], 0, "{name}: {c}");
        assert!(c["connection"]["last_failure"].is_null(), "{name}: {c}");
        assert!(c["connection"]["error_kind"].is_null(), "{name}: {c}");
        let (took, result) = svc.shutdown().await;
        result.unwrap();
        assert!(
            took < Duration::from_secs(10),
            "{name}: stopped in {took:?}"
        );
        assert_eq!(site.files(".mp4"), 3, "{name}: the main stream recorded");
        let log = capture.text();
        assert!(!log.contains("192.0.2.10"), "{name}: no host logged: {log}");
        assert!(counters.dropped.load(Ordering::SeqCst), "{name}: released");
    }
}

/// Criterion 4: shutdown stops sub sessions within the existing deadline: with the deadline shrunk to 3 s, a
/// sub session that hangs in `open` and one that streams and never ends are both gone (their sources dropped,
/// so their credentials with them) when `run` returns `Clean`.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_stops_sub_sessions_within_the_deadline() {
    for hangs in [true, false] {
        let site = Site::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let (sub_tx, sub_rx) = mpsc::unbounded_channel();
        let (sub, counters) = Src::new(if hangs {
            Script::Hangs
        } else {
            Script::Frames(Some(sub_rx))
        });
        let mut tuning = quick();
        tuning.shutdown_deadline = Duration::from_secs(3);
        let svc = site
            .start(
                vec![CameraInput {
                    camera: camera_with_sub("cam-ok"),
                    source: Src::live(rx),
                    sub: Some(sub),
                }],
                tuning,
            )
            .await;
        eventually("the sub session was opened", || async {
            counters.opens.load(Ordering::SeqCst) >= 1
        })
        .await;
        for f in frames(0, 3, base()) {
            tx.send(f).unwrap();
            sub_tx.send(frames(0, 1, base()).remove(0)).ok();
        }
        assert!(!counters.dropped.load(Ordering::SeqCst), "running");
        let (took, result) = svc.shutdown().await;
        assert_eq!(result.unwrap(), Stopped::Clean, "hangs = {hangs}");
        assert!(took < Duration::from_secs(3), "hangs = {hangs}: {took:?}");
        assert!(
            counters.dropped.load(Ordering::SeqCst),
            "hangs = {hangs}: the sub session was still holding its source"
        );
    }
}

/// A sub session that cannot see the stop (its `open` blocks a worker for 3 s) overruns the 1 s deadline, and
/// the service says so: the sub session counts in the verdict of `run` like every other part. With the main
/// stream healthy, only the sub session can be the overrun.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sub_session_that_overruns_the_deadline_fails_the_shutdown() {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub, counters) = Src::new(Script::Blocks(Duration::from_secs(3)));
    let mut tuning = quick();
    tuning.shutdown_deadline = Duration::from_secs(1);
    let svc = site
        .start(
            vec![CameraInput {
                camera: camera_with_sub("cam-ok"),
                source: Src::live(rx),
                sub: Some(sub),
            }],
            tuning,
        )
        .await;
    for f in frames(0, 3, base()) {
        tx.send(f).unwrap();
    }
    eventually("the sub session is stuck in open", || async {
        counters.opens.load(Ordering::SeqCst) >= 1
    })
    .await;
    let (_, result) = svc.shutdown().await;
    assert!(
        matches!(result, Err(ServeError::ShutdownTimeout(_))),
        "{result:?}"
    );
}

/// A sub session that does not stop in time is reported as an overrun and aborted, whichever of its tasks it
/// is: the supervisor, the feeder or the hub's pump (a table, one at a time).
#[tokio::test(start_paused = true)]
async fn end_sub_reports_and_aborts_a_part_that_overran_the_deadline() {
    for stuck in ["supervisor", "feeder", "pump", "none"] {
        let task = |name: &str| {
            if name == stuck {
                tokio::spawn(std::future::pending::<()>())
            } else {
                tokio::spawn(async {})
            }
        };
        let (supervisor, feeder) = (task("supervisor"), task("feeder"));
        let (pump, ticks) = (task("pump"), tokio::spawn(std::future::pending::<()>()));
        let probes = [
            supervisor.abort_handle(),
            feeder.abort_handle(),
            pump.abort_handle(),
            ticks.abort_handle(),
        ];
        let limits = wardenlens_core::live::LiveLimits::new(
            wardenlens_core::live::LiveLimitsInput::default(),
        )
        .unwrap();
        let hub = wardenlens_live::LiveHub::new(
            CameraId::new("cam-ok").unwrap(),
            wardenlens_core::catalogue::StreamRole::Sub,
            limits,
            InstantClock::new(),
        );
        let sub = super::super::live::SubStarted {
            supervisor,
            feeder,
            tasks: wardenlens_live::ProducerTasks { pump, ticks },
            hub: hub.handle(),
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let on_time = super::super::end_sub(deadline, sub).await;
        assert_eq!(on_time, stuck == "none", "stuck = {stuck}");
        tokio::task::yield_now().await;
        assert!(
            probes.iter().all(tokio::task::AbortHandle::is_finished),
            "stuck = {stuck}: a sub task was left running"
        );
    }
}

// ---- the live route through the real accept loop ---------------------------------------------------------

type H2Send = hyper::client::conn::http2::SendRequest<AxumBody>;

async fn h2_client(addr: SocketAddr) -> H2Send {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (send, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tcp))
            .await
            .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    send
}

fn live_request(token: &str, query: &str) -> Request<AxumBody> {
    Request::builder()
        .uri(format!("http://test/api/v1/cameras/cam-ok/live{query}"))
        .header("authorization", format!("Bearer {token}"))
        .body(AxumBody::empty())
        .unwrap()
}

/// A camera recording from 8 synthetic frames, a service whose accept loop offers HTTP/2.
async fn live_service(site: &Site) -> (Running_, mpsc::UnboundedSender<Frame>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut tuning = quick();
    tuning.http.http2 = true;
    let svc = site
        .start(
            vec![CameraInput {
                camera: camera("cam-ok", "192.0.2.10"),
                source: Src::live(rx),
                sub: None,
            }],
            tuning,
        )
        .await;
    for f in frames(0, 8, base()) {
        tx.send(f).unwrap();
    }
    (svc, tx)
}

/// The live route runs behind the R9 abort handle: on ONE connection of the real accept loop the live
/// sub-cap (10 by default) refuses the eleventh stream with `503 use_ws` and `Retry-After: 5`. A request
/// without the `ConnectionControl` extension is not budgeted at all and would be admitted: the per-principal
/// cap is 16.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_through_the_accept_loop_carries_the_connection_control() {
    let site = Site::new();
    let (svc, _tx) = live_service(&site).await;
    let mut client = h2_client(svc.addr).await;
    let mut open = Vec::new();
    for n in 0..10 {
        let resp = tokio::time::timeout(
            GUARD,
            client.send_request(live_request(&svc.token, "?stream=main")),
        )
        .await
        .expect("the stream starts")
        .unwrap();
        assert_eq!(resp.status(), 200, "stream {n}");
        assert_eq!(
            resp.headers()["content-type"]
                .to_str()
                .unwrap()
                .split(';')
                .next(),
            Some("video/mp4")
        );
        // Held open: the budget counts streams, and the guard lives in the body.
        open.push(resp);
    }
    let refused = tokio::time::timeout(
        GUARD,
        client.send_request(live_request(&svc.token, "?stream=main")),
    )
    .await
    .expect("answered")
    .unwrap();
    assert_eq!(
        refused.status(),
        503,
        "the eleventh stream on one connection"
    );
    assert_eq!(refused.headers()["retry-after"], "5");
    let body = axum::body::to_bytes(AxumBody::new(refused.into_body()), 4096)
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&body).contains("use_ws"),
        "{body:?}"
    );
    // Another connection has a budget of its own.
    let mut other = h2_client(svc.addr).await;
    let resp = tokio::time::timeout(
        GUARD,
        other.send_request(live_request(&svc.token, "?stream=main")),
    )
    .await
    .expect("the stream starts")
    .unwrap();
    assert_eq!(resp.status(), 200);
    drop((open, resp));
    svc.shutdown().await.1.unwrap();
}

/// The first line of the answer to a live request on a fresh HTTP/1 connection from loopback.
async fn live_status(addr: SocketAddr, token: &str, extra_headers: &str) -> u16 {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /api/v1/cameras/cam-ok/live?stream=main HTTP/1.1\r\nHost: x\r\n\
         Authorization: Bearer {token}\r\n{extra_headers}\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tokio::time::timeout(GUARD, s.read(&mut chunk))
            .await
            .expect("an answer")
            .unwrap();
        assert!(n > 0, "closed before the head");
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    text.split(' ').nth(1).unwrap().parse().unwrap()
}

/// The classifier is built from the config (`live.local_networks`, `api.trusted_proxies`, the default tailnet
/// prefixes) and handed to the live route with `with_classifier`: a loopback peer is local by default, remote
/// when `live.local_networks` does not list it, and forwarding headers count only from a trusted proxy.
#[tokio::test(flavor = "multi_thread")]
async fn the_live_route_classes_clients_by_the_configured_networks() {
    // (name, `[api]` extra, `[live]` extra, request headers, status)
    let table = [
        ("default, loopback is local", "", "", "", 200),
        (
            "local_networks without loopback: remote",
            "",
            "local_networks = [\"10.99.0.0/16\"]",
            "",
            403,
        ),
        (
            "local_networks with loopback: local",
            "",
            "local_networks = [\"127.0.0.0/8\"]",
            "",
            200,
        ),
        (
            "forwarding header from an untrusted peer: remote",
            "",
            "",
            "X-Forwarded-For: 192.168.1.5\r\n",
            403,
        ),
        (
            "trusted proxy forwarding a local client",
            "trusted_proxies = [\"127.0.0.0/8\"]",
            "",
            "X-Forwarded-For: 192.168.1.5\r\n",
            200,
        ),
        (
            "trusted proxy forwarding a public client",
            "trusted_proxies = [\"127.0.0.0/8\"]",
            "",
            "X-Forwarded-For: 203.0.113.9\r\n",
            403,
        ),
        (
            "trusted proxy forwarding a tailnet client",
            "trusted_proxies = [\"127.0.0.0/8\"]",
            "",
            "X-Forwarded-For: 100.64.1.2\r\n",
            403,
        ),
    ];
    for (name, api, live, headers, want) in table {
        let site = Site::with_net(api, live);
        let (svc, _tx) = live_service(&site).await;
        let got = live_status(svc.addr, &svc.token, headers).await;
        assert_eq!(got, want, "{name}");
        svc.shutdown().await.1.unwrap();
    }
}

/// Unit view of the config's classifier: the lists reach the classifier as configured, and the tailnet default
/// stays (no config key).
#[test]
fn the_classifier_is_built_from_the_config() {
    let site = Site::with_net(
        "trusted_proxies = [\"192.0.2.0/24\"]",
        "local_networks = [\"10.99.0.0/16\"]",
    );
    let c = super::super::live::classifier(&site.config);
    let none = wardenlens_core::live::ForwardHeaders::default();
    let class = |ip: &str| c.classify(ip.parse().unwrap(), &none);
    assert_eq!(class("10.99.1.1"), Local);
    assert_eq!(
        class("10.1.1.1"),
        Remote,
        "the default private ranges are replaced"
    );
    assert_eq!(class("127.0.0.1"), Remote);
    assert_eq!(class("100.64.1.1"), Remote, "tailnet prefixes stay remote");
}

/// The router's live source maps (camera, stream) to the right hub and refuses the rest with the cause: an
/// unknown camera, a camera with no sub hub. Table over every combination; the subscriber lands on the named
/// hub only.
#[tokio::test]
async fn the_live_source_routes_each_camera_and_stream_to_its_own_hub() {
    use wardenlens_core::catalogue::StreamRole;
    use wardenlens_core::live::{LiveError, LiveLimits, LiveLimitsInput};

    let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
    let hub = |id: &str, role| {
        let hub = wardenlens_live::LiveHub::new(
            CameraId::new(id).unwrap(),
            role,
            limits,
            InstantClock::new(),
        );
        for f in frames(0, 3, base()) {
            hub.publish(f);
        }
        hub
    };
    let (a_main, a_sub, b_main) = (
        hub("cam-a", StreamRole::Main),
        hub("cam-a", StreamRole::Sub),
        hub("cam-b", StreamRole::Main),
    );
    let hubs = super::super::live::Hubs::new([
        (
            CameraId::new("cam-a").unwrap(),
            a_main.handle(),
            Some(a_sub.handle()),
        ),
        (CameraId::new("cam-b").unwrap(), b_main.handle(), None),
    ]);
    // (camera, stream, the hub that gets the subscriber: 0 a-main, 1 a-sub, 2 b-main; or the refusal)
    let table = [
        ("cam-a", Stream::Main, Ok(0)),
        ("cam-a", Stream::Sub, Ok(1)),
        ("cam-b", Stream::Main, Ok(2)),
        ("cam-b", Stream::Sub, Err(LiveError::NoSuchStream)),
        ("cam-c", Stream::Main, Err(LiveError::NoSuchCamera)),
        ("cam-c", Stream::Sub, Err(LiveError::NoSuchCamera)),
    ];
    for (camera, stream, want) in table {
        let id = CameraId::new(camera).unwrap();
        let before = [&a_main, &a_sub, &b_main].map(wardenlens_live::LiveHub::subscriber_count);
        let got = LiveSource::subscribe(&hubs, &id, stream, Mode::All).await;
        let after = [&a_main, &a_sub, &b_main].map(wardenlens_live::LiveHub::subscriber_count);
        match (got, want) {
            (Ok(_held), Ok(n)) => {
                for i in 0..3 {
                    assert_eq!(
                        after[i],
                        before[i] + usize::from(i == n),
                        "{camera} {stream:?}: hub {i}"
                    );
                }
            }
            (Err(got), Err(want)) => assert_eq!(got, want, "{camera} {stream:?}"),
            (got, want) => panic!("{camera} {stream:?}: {:?} vs {want:?}", got.map(|_| ())),
        }
    }
}
