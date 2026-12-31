//! #302: the on-demand sub-stream session and the live hub wired in `run` (ADR 0008 sections 1 and 4; ADR 0002
//! section 1). Fake sources, temporary volumes, loopback sockets only. The support here (fake sources,
//! viewers) is shared with `live_route_302` and `lease_302`.
//!
//! * the main stream's recording is byte-identical whatever live does (no sub stream, a sub stream, a stalled
//!   or a draining viewer), and the sub stream is never recorded;
//! * a camera without a sub path runs main only and logs once; nothing opens a sub session until a viewer asks;
//! * a failing sub session never touches the main stream's link state or recording;
//! * shutdown stops sub sessions inside the existing deadline, after every main stream is flushed.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;

use wardenlens_core::live::{LiveLimits, LiveLimitsInput};

use super::super::ui::tests::Capture;
use super::*;

/// Hang guard (TEST-5): far above host load, never a measurement.
pub(super) const GUARD: Duration = Duration::from_secs(30);

/// An hour ago: recent enough that the storage loop leaves the segments in the hot tier. The recorded bytes
/// depend on the frames' offsets only, so two runs can be compared by content.
pub(super) fn base() -> i64 {
    now_ms() - 3_600_000
}

/// What a fake session does.
pub(super) enum Script {
    /// Frames pushed by the test.
    Frames(Option<mpsc::UnboundedReceiver<Frame>>),
    /// Frames pushed by the test. The stream breaks when it drops its sender, and every later `open` fails with this
    /// error.
    FramesThen(Option<mpsc::UnboundedReceiver<Frame>>, IngestError),
    /// `open` succeeds every time and the stream never delivers (a connected, silent camera).
    Idle,
    /// `open` fails every time.
    Fails,
    /// `open` fails every time with this error.
    Refuses(IngestError),
    /// Every stream has a picture each second, without an end.
    Endless,
    /// The first `open` fails, and then it is [`Script::Endless`].
    RefusesFirst(IngestError),
    /// `open` never completes.
    Hangs,
    /// Connects and delivers these frames, then blocks its worker thread in the stream until the test releases
    /// it (a stalled driver that cannot see the stop); `blocked` is set once it is blocked.
    StallAfter(VecDeque<Frame>, std_mpsc::Receiver<()>),
    /// Delivers these frames, then the stream fails.
    ErrAfter(VecDeque<Frame>),
}

/// A source with counters, shared with the test.
pub(super) struct Src {
    script: Script,
    c: Counters,
}

/// How often a source was opened, how many of its streams were dropped, and whether the source itself was
/// dropped (its owner ended and released it, and its credential with it).
#[derive(Clone, Default)]
pub(super) struct Counters {
    pub(super) opens: Arc<AtomicUsize>,
    pub(super) streams_dropped: Arc<AtomicUsize>,
    pub(super) dropped: Arc<AtomicBool>,
    /// A stalled stream is blocked in its worker thread (see [`Script::StallAfter`]).
    pub(super) blocked: Arc<AtomicBool>,
    /// Lets a stalled stream block (see [`Script::StallAfter`]); a permit stored before it asks is kept.
    pub(super) arm: Arc<tokio::sync::Notify>,
}

impl Src {
    pub(super) fn new(script: Script) -> (Self, Counters) {
        let c = Counters::default();
        (
            Self {
                script,
                c: c.clone(),
            },
            c,
        )
    }

    pub(super) fn live(rx: mpsc::UnboundedReceiver<Frame>) -> Self {
        Self::new(Script::Frames(Some(rx))).0
    }
}

impl Drop for Src {
    fn drop(&mut self) {
        self.c.dropped.store(true, Ordering::SeqCst);
    }
}

pub(super) struct SrcStream {
    kind: Kind,
    dropped: Arc<AtomicUsize>,
}

enum Kind {
    Live(FakeStream),
    UntilClosed(mpsc::UnboundedReceiver<Frame>),
    Idle,
    /// The number of the next picture.
    Endless(u32),
    Err(VecDeque<Frame>),
    Stall(
        VecDeque<Frame>,
        std_mpsc::Receiver<()>,
        Arc<AtomicBool>,
        Arc<tokio::sync::Notify>,
    ),
}

impl Drop for SrcStream {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

impl FrameSource for SrcStream {
    async fn next_frame(&mut self) -> Result<Option<Frame>, IngestError> {
        match &mut self.kind {
            Kind::Live(s) => s.next_frame().await,
            Kind::UntilClosed(rx) => match rx.recv().await {
                Some(frame) => Ok(Some(frame)),
                None => Err(IngestError::StreamFailed),
            },
            Kind::Idle => std::future::pending().await,
            Kind::Endless(next) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                *next += 1;
                Ok(frames(*next - 1, 1, base()).pop())
            }
            Kind::Err(q) => q
                .pop_front()
                .map_or(Err(IngestError::OpenFailed), |f| Ok(Some(f))),
            Kind::Stall(q, release, blocked, arm) => {
                if let Some(f) = q.pop_front() {
                    return Ok(Some(f));
                }
                // Blocking inside a poll starves the tasks that poll queued on this worker (tokio's LIFO
                // slot is not stolen), so the frames already sent must have been taken first: wait for the
                // test to say they were.
                arm.notified().await;
                blocked.store(true, Ordering::SeqCst);
                // Released by the test (or by its sender dropping); the guard bounds a test that forgot.
                let _ = release.recv_timeout(GUARD);
                Err(IngestError::OpenFailed)
            }
        }
    }
}

impl StreamSource for Src {
    type Stream = SrcStream;

    fn open(
        &mut self,
        _idle: Duration,
    ) -> impl Future<Output = Result<SrcStream, IngestError>> + Send {
        self.c.opens.fetch_add(1, Ordering::SeqCst);
        let dropped = Arc::clone(&self.c.streams_dropped);
        let stream = |kind| SrcStream { kind, dropped };
        let out = match &mut self.script {
            Script::Frames(rx) => Some(
                rx.take()
                    .map(|rx| stream(Kind::Live(FakeStream(VecDeque::new(), rx))))
                    .ok_or(IngestError::OpenFailed),
            ),
            Script::FramesThen(rx, error) => Some(
                rx.take()
                    .map(|rx| stream(Kind::UntilClosed(rx)))
                    .ok_or(*error),
            ),
            Script::Idle => Some(Ok(stream(Kind::Idle))),
            Script::Fails => Some(Err(IngestError::OpenFailed)),
            Script::Refuses(error) => Some(Err(*error)),
            Script::Endless => Some(Ok(stream(Kind::Endless(0)))),
            Script::RefusesFirst(error) => {
                let error = *error;
                self.script = Script::Endless;
                Some(Err(error))
            }
            Script::Hangs => None,
            Script::StallAfter(q, release) => {
                // The receiver moves into the one stream this source opens; a reopen fails.
                let (_, dead) = std_mpsc::channel();
                let release = std::mem::replace(release, dead);
                Some(Ok(stream(Kind::Stall(
                    std::mem::take(q),
                    release,
                    Arc::clone(&self.c.blocked),
                    Arc::clone(&self.c.arm),
                ))))
            }
            Script::ErrAfter(q) => Some(Ok(stream(Kind::Err(std::mem::take(q))))),
        };
        async move {
            match out {
                Some(r) => r,
                None => std::future::pending().await,
            }
        }
    }
}

pub(super) fn camera_with_sub(id: &str) -> Camera {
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

/// The contents of every hot-tier segment, in the order of their names (which carry the run's times).
fn segments(site: &Site) -> Vec<Vec<u8>> {
    let mut named = std::collections::BTreeMap::new();
    let mut stack = vec![site.hot()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "mp4") {
                named.insert(p.display().to_string(), fs::read(&p).unwrap());
            }
        }
    }
    named.into_values().collect()
}

/// A live request on its own HTTP/1 connection from loopback; the head is not read.
pub(super) async fn open_viewer(addr: SocketAddr, token: &str, query: &str) -> TcpStream {
    open_viewer_of(addr, token, "cam-ok", query).await
}

/// As [`open_viewer`], for camera `camera`.
pub(super) async fn open_viewer_of(
    addr: SocketAddr,
    token: &str,
    camera: &str,
    query: &str,
) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /api/v1/cameras/{camera}/live{query} HTTP/1.1\r\nHost: x\r\n\
         Authorization: Bearer {token}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    s
}

/// Reads the head of a response; the status, the head text and what followed it in the same reads.
pub(super) async fn read_head(s: &mut TcpStream) -> (u16, String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(at + 4);
            let head = String::from_utf8_lossy(&buf).into_owned();
            let status = head.split(' ').nth(1).unwrap().parse().unwrap();
            return (status, head, rest);
        }
        let n = tokio::time::timeout(GUARD, s.read(&mut chunk))
            .await
            .expect("an answer")
            .unwrap();
        assert!(n > 0, "closed before the head");
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// What a test does with the live side while the camera records.
#[derive(Clone, Copy, Debug)]
enum Viewer {
    /// Nobody watches.
    None,
    /// A viewer of the main stream and one of the sub stream that never read.
    Stalled,
    /// A viewer of each stream that reads everything as fast as it can.
    Draining,
}

/// Records 21 synthetic frames of `cam-ok` and returns the hot tier's segments after a clean shutdown. `sub`
/// gives the camera a sub stream that delivers 30 other frames (never recorded) once a viewer starts it.
async fn recorded(sub: bool, viewer: Viewer) -> Vec<Vec<u8>> {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub_tx, sub_rx) = mpsc::unbounded_channel();
    let (sub_src, sub_counters) = Src::new(Script::Frames(Some(sub_rx)));
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: if sub {
                    camera_with_sub("cam-ok")
                } else {
                    camera("cam-ok", "192.0.2.10")
                },
                source: Src::live(rx),
                sub: sub.then_some(sub_src),
            }],
            quick(),
        )
        .await;
    // Both streams explicitly: a camera without a sub stream answers the sub request `404`.
    let mut held = Vec::new();
    let mut readers = Vec::new();
    if !matches!(viewer, Viewer::None) {
        for query in ["?stream=main", "?stream=sub"] {
            let socket = open_viewer(svc.addr, &svc.token, query).await;
            match viewer {
                Viewer::Draining => readers.push(tokio::spawn(async move {
                    let mut socket = socket;
                    let mut sink = [0u8; 4096];
                    while socket.read(&mut sink).await.is_ok_and(|n| n > 0) {}
                })),
                _ => held.push(socket),
            }
        }
    }
    for f in frames(0, 21, base()) {
        tx.send(f).unwrap();
    }
    if sub {
        // Other frames, a different count and other times: if they were recorded the files would differ.
        for f in frames(0, 30, base() + 500) {
            sub_tx.send(f).unwrap();
        }
    }
    if sub && !matches!(viewer, Viewer::None) {
        eventually("the viewer started the sub session", || async {
            sub_counters.opens.load(Ordering::SeqCst) == 1
        })
        .await;
    }
    eventually("two segments closed and the third is open", || async {
        let (status, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
        status == 200
            && body["segments"].as_array().is_some_and(|s| s.len() == 2)
            && site.files(".part") == 1
    })
    .await;
    if sub && matches!(viewer, Viewer::None) {
        assert_eq!(
            sub_counters.opens.load(Ordering::SeqCst),
            0,
            "a sub session was opened with nobody watching"
        );
    }
    let (took, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    assert!(took < Duration::from_secs(10), "stopped in {took:?}");
    for r in readers {
        r.abort();
    }
    drop(held);
    segments(&site)
}

/// The recorder gets every frame whatever live does. The baseline has no sub stream and no viewer; each other
/// case adds a sub stream with its own frames, a stalled viewer or a draining one.
#[tokio::test(flavor = "multi_thread")]
async fn the_main_recording_is_byte_identical_with_and_without_live_viewers_and_a_sub_stream() {
    let baseline = recorded(false, Viewer::None).await;
    assert_eq!(baseline.len(), 3, "the baseline recorded three segments");
    assert!(baseline.iter().all(|b| !b.is_empty()));
    for (sub, viewer) in [
        (false, Viewer::Stalled),
        (false, Viewer::Draining),
        (true, Viewer::None),
        (true, Viewer::Stalled),
        (true, Viewer::Draining),
    ] {
        let got = recorded(sub, viewer).await;
        assert_eq!(
            got.len(),
            baseline.len(),
            "sub = {sub}, viewer = {viewer:?}: the same files"
        );
        for (i, (w, h)) in baseline.iter().zip(&got).enumerate() {
            assert!(
                w == h,
                "sub = {sub}, viewer = {viewer:?}: file {i} differs from the baseline"
            );
        }
    }
}

/// A camera without a sub path runs main only and logs once (the camera with one does not log it), it still
/// records, and no camera opens a sub session while nobody watches.
#[tokio::test]
async fn a_camera_without_a_sub_path_runs_main_only_and_logs_once() {
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub_src, sub_counters) = Src::new(Script::Idle);
    let svc = site
        .start(
            vec![
                CameraInput {
                    registration: None,
                    camera: camera("cam-a", "192.0.2.10"),
                    source: Src::live(rx),
                    sub: None,
                },
                CameraInput {
                    registration: None,
                    camera: camera_with_sub("cam-b"),
                    source: Src::new(Script::Fails).0,
                    sub: Some(sub_src),
                },
            ],
            quick(),
        )
        .await;
    for f in frames(0, 3, base()) {
        tx.send(f).unwrap();
    }
    eventually("cam-a records", || async { site.files(".part") == 1 }).await;
    assert_eq!(sub_counters.opens.load(Ordering::SeqCst), 0, "on demand");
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

/// Whatever a sub session does wrong, the main stream's link state, failure record and recording are
/// untouched. Table over the ways a sub session fails; a viewer of the sub stream starts each.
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
                    registration: None,
                    camera: camera_with_sub("cam-ok"),
                    source: Src::live(rx),
                    sub: Some(sub),
                }],
                quick(),
            )
            .await;
        let _viewer = open_viewer(svc.addr, &svc.token, "?stream=sub").await;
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

/// `tuning` with a stop that has 8 s, a time that a busy host can meet, and in which nothing but the stop ends a viewer or his
/// wait: HTTP waits 30 s for open requests (5 s in the product) and a viewer 25 s for the first picture (8 s): the API cuts the 30 s
/// asked for here to its request timeout less 5 s. A sub session stays 30 s without a viewer.
pub(super) fn only_the_stop_ends_a_viewer(tuning: &mut Tuning) {
    tuning.shutdown_deadline = Duration::from_secs(8);
    tuning.http.grace = Duration::from_secs(30);
    let limits = LiveLimitsInput {
        sub_start_secs: 30,
        max_streams_per_principal: 32,
        ..LiveLimitsInput::default()
    };
    tuning.live_limits = Some(LiveLimits::new(limits).unwrap());
}

/// With the deadline shrunk to 8 s, a sub session that hangs in `open` and one that streams and never ends are
/// both gone (their sources dropped, so their credentials with them) when `run` returns `Clean`.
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
        only_the_stop_ends_a_viewer(&mut tuning);
        let svc = site
            .start(
                vec![CameraInput {
                    registration: None,
                    camera: camera_with_sub("cam-ok"),
                    source: Src::live(rx),
                    sub: Some(sub),
                }],
                tuning,
            )
            .await;
        let _viewer = open_viewer(svc.addr, &svc.token, "?stream=sub").await;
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
        assert!(took < Duration::from_secs(8), "hangs = {hangs}: {took:?}");
        assert!(
            counters.dropped.load(Ordering::SeqCst),
            "hangs = {hangs}: the sub session was still holding its source"
        );
    }
}

/// A sub session that cannot see the stop (its stream blocks a worker thread) overruns the 1 s deadline and the
/// service says so, but the main stream's open segment is closed and indexed (no `.part`, listed after a
/// restart). The viewer of the sub stream got its `200` first, so it ends with the HTTP stop and only the sub
/// session is the overrun.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_sub_session_fails_the_shutdown_but_not_the_mains_flush() {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (release, stalled) = std_mpsc::channel();
    let (sub, counters) = Src::new(Script::StallAfter(frames(0, 8, base()).into(), stalled));
    let mut tuning = quick();
    tuning.shutdown_deadline = Duration::from_secs(1);
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera_with_sub("cam-ok"),
                source: Src::live(rx),
                sub: Some(sub),
            }],
            tuning,
        )
        .await;
    let mut viewer = open_viewer(svc.addr, &svc.token, "?stream=sub").await;
    assert_eq!(
        read_head(&mut viewer).await.0,
        200,
        "the sub stream is live"
    );
    // The viewer has its frames: now the stream may block its worker thread.
    counters.arm.notify_one();
    for f in frames(0, 3, base()) {
        tx.send(f).unwrap();
    }
    eventually("the sub stream is stuck", || async {
        counters.blocked.load(Ordering::SeqCst)
    })
    .await;
    eventually("the main segment is open", || async {
        site.files(".part") == 1
    })
    .await;
    let (_, result) = svc.shutdown().await;
    assert!(
        matches!(result, Err(ServeError::ShutdownTimeout(_))),
        "{result:?}"
    );
    assert_eq!(site.files(".part"), 0, "the main's open segment was closed");
    assert_eq!(site.files(".mp4"), 1);
    // Release the blocked worker, then restart: the segment is indexed.
    release.send(()).unwrap();
    eventually("the stopped service released the index", || async {
        Index::open(site.config.database_path()).is_ok()
    })
    .await;
    let svc = site.start::<Fake>(Vec::new(), quick()).await;
    let (status, list) = svc.get("/api/v1/recordings?camera=cam-ok").await;
    assert_eq!(status, 200);
    assert_eq!(list["segments"].as_array().unwrap().len(), 1);
    svc.shutdown().await.1.unwrap();
}

/// The order of the stop: every camera's recorder is joined before any sub session (a sub session that cannot
/// stop must not cost a later camera its final flush). Read from the log of two cameras with a sub each.
#[tokio::test]
async fn every_main_stream_is_stopped_before_any_sub_session_is_joined() {
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let site = Site::new();
    let mut inputs = Vec::new();
    let mut keep = Vec::new();
    for id in ["cam-a", "cam-b"] {
        let (tx, rx) = mpsc::unbounded_channel();
        keep.push(tx);
        inputs.push(CameraInput {
            registration: None,
            camera: camera_with_sub(id),
            source: Src::live(rx),
            sub: Some(Src::new(Script::Idle).0),
        });
    }
    let svc = site.start(inputs, quick()).await;
    let mut viewers = Vec::new();
    for (id, tx) in ["cam-a", "cam-b"].into_iter().zip(&keep) {
        viewers.push(open_viewer_of(svc.addr, &svc.token, id, "?stream=sub").await);
        for f in frames(0, 3, base()) {
            tx.send(f).unwrap();
        }
    }
    eventually("both cameras record", || async { site.files(".part") == 2 }).await;
    svc.shutdown().await.1.unwrap();
    let log = capture.text();
    let at = |what: &str| -> Vec<usize> {
        log.lines()
            .enumerate()
            .filter(|(_, l)| l.contains(what))
            .map(|(i, _)| i)
            .collect()
    };
    let (recorders, subs) = (at("recorder stopped"), at("sub session joined"));
    assert_eq!((recorders.len(), subs.len()), (2, 2), "{log}");
    assert!(recorders.iter().max() < subs.iter().min(), "{log}");
}
