//! Adversary round 1 for #302: the sub-stream session, the live hub and the live route in `run`.
//! Fake sources, temporary volumes and loopback sockets only.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::ui::tests::Capture;
use super::live_302::{only_the_stop_ends_a_viewer, open_viewer_of};
use super::*;

const GUARD: Duration = Duration::from_secs(30);

fn base() -> i64 {
    now_ms() - 3_600_000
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

/// What an adversarial fake source does.
enum Mode_ {
    /// Frames pushed by the test (the main stream).
    Frames(Option<mpsc::UnboundedReceiver<Frame>>),
    /// An always-ready stream of large keyframes, without end.
    Flood,
    /// Opens, delivers one keyframe, then the stream fails; every time (a tight flap).
    Flap,
    /// `open` fails every time.
    Fails,
    /// `open` never completes.
    Hangs,
}

struct Adv {
    mode: Mode_,
    opens: Arc<AtomicUsize>,
}

impl Adv {
    fn new(mode: Mode_) -> (Self, Arc<AtomicUsize>) {
        let opens = Arc::new(AtomicUsize::new(0));
        (
            Self {
                mode,
                opens: Arc::clone(&opens),
            },
            opens,
        )
    }
}

enum AdvStream {
    Live(FakeStream),
    Flood(u32),
    Once(Option<Frame>),
}

/// A 512 KiB keyframe carrying its parameter sets.
fn big_key(i: u32) -> Frame {
    let len: u32 = 512 * 1024;
    let mut v = len.to_be_bytes().to_vec();
    v.push(0x65);
    v.push(0x88);
    v.resize(4 + usize::try_from(len).unwrap(), 0xbb);
    Frame::new(
        v,
        true,
        i.wrapping_mul(9000),
        Timestamp::from_unix_millis(base() + i64::from(i) * 100),
        Some(H264Params::new(SPS.to_vec(), PPS.to_vec())),
        i == 0,
    )
}

impl FrameSource for AdvStream {
    async fn next_frame(&mut self) -> Result<Option<Frame>, IngestError> {
        match self {
            Self::Live(s) => s.next_frame().await,
            Self::Flood(i) => {
                let f = big_key(*i);
                *i = i.wrapping_add(1);
                Ok(Some(f))
            }
            Self::Once(f) => f
                .take()
                .map_or(Err(IngestError::OpenFailed), |f| Ok(Some(f))),
        }
    }
}

impl StreamSource for Adv {
    type Stream = AdvStream;

    fn open(
        &mut self,
        _idle: Duration,
    ) -> impl Future<Output = Result<AdvStream, IngestError>> + Send {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let out = match &mut self.mode {
            Mode_::Frames(rx) => Some(
                rx.take()
                    .map(|rx| AdvStream::Live(FakeStream(VecDeque::new(), rx)))
                    .ok_or(IngestError::OpenFailed),
            ),
            Mode_::Flood => Some(Ok(AdvStream::Flood(0))),
            Mode_::Flap => Some(Ok(AdvStream::Once(Some(big_key(0))))),
            Mode_::Fails => Some(Err(IngestError::OpenFailed)),
            Mode_::Hangs => None,
        };
        async move {
            match out {
                Some(r) => r,
                None => std::future::pending().await,
            }
        }
    }
}

fn live(rx: mpsc::UnboundedReceiver<Frame>) -> Adv {
    Adv::new(Mode_::Frames(Some(rx))).0
}

/// Every segment file's bytes (by content order, not by name: names carry the run's times).
fn mp4_contents(site: &Site) -> Vec<Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![site.hot()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "mp4") {
                let rel = p.strip_prefix(site.hot()).unwrap().display().to_string();
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    out.into_values().collect()
}

/// Records 21 main frames of `cam-ok` with `sub` as its sub session; returns the segments after a clean stop.
async fn record_with(sub: Option<Adv>) -> Vec<Vec<u8>> {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let has_sub = sub.is_some();
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: if has_sub {
                    camera_with_sub("cam-ok")
                } else {
                    camera("cam-ok", "192.0.2.10")
                },
                source: live(rx),
                sub,
            }],
            quick(),
        )
        .await;
    // The sub session is on demand (ADR 0008 section 1): a viewer of the sub stream starts it.
    let _viewer = if has_sub {
        Some(open_viewer_of(svc.addr, &svc.token, "cam-ok", "?stream=sub").await)
    } else {
        None
    };
    for f in frames(0, 21, base()) {
        tx.send(f).unwrap();
    }
    eventually("two segments closed and the third is open", || async {
        let (status, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
        status == 200
            && body["segments"].as_array().is_some_and(|s| s.len() == 2)
            && site.files(".part") == 1
    })
    .await;
    let (took, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    assert!(took < Duration::from_secs(10), "stopped in {took:?}");
    mp4_contents(&site)
}

/// A sub stream that floods 512 KiB keyframes as fast as the runtime polls (far above the tee's byte budget)
/// leaves the main recording byte-identical and the shutdown clean.
#[tokio::test(flavor = "multi_thread")]
async fn a_flooding_sub_stream_leaves_the_main_recording_byte_identical() {
    let baseline = record_with(None).await;
    assert_eq!(baseline.len(), 3);
    let flooded = record_with(Some(Adv::new(Mode_::Flood).0)).await;
    assert_eq!(flooded.len(), baseline.len());
    for (i, (w, h)) in baseline.iter().zip(&flooded).enumerate() {
        assert!(w == h, "segment {i} differs under a flooding sub stream");
    }
}

/// ADR 0008 section 1: "The `sub` hub needs a second RTSP session per camera (risk 1). It is **on demand**: the
/// first subscriber acquires a `SubLease`, the last release starts a `live.sub_linger_secs` timer". With nobody
/// watching, the camera must hold no sub session.
#[tokio::test(flavor = "multi_thread")]
async fn the_sub_session_is_not_opened_while_nobody_watches() {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub, opens) = Adv::new(Mode_::Hangs);
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera_with_sub("cam-ok"),
                source: live(rx),
                sub: Some(sub),
            }],
            quick(),
        )
        .await;
    for f in frames(0, 3, base()) {
        tx.send(f).unwrap();
    }
    eventually("the main stream records", || async {
        site.files(".part") == 1
    })
    .await;
    let opened = opens.load(Ordering::SeqCst);
    svc.shutdown().await.1.unwrap();
    assert_eq!(
        opened, 0,
        "a sub session was opened with no live subscriber (ADR 0008 section 1: on demand)"
    );
}

/// A sub stream that opens, delivers a frame and fails, every time, must not reconnect in a tight loop: the
/// backoff (2 s base, 5 s cap) bounds the attempts, and the log is rate-limited. Measured cost bound over a
/// 4.5 s window: at most 3 attempts (0 s, >= 2 s, >= 4 s) and far fewer log lines than attempts allow.
#[tokio::test]
async fn a_flapping_sub_stream_reconnects_with_backoff_and_a_bounded_log() {
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub, opens) = Adv::new(Mode_::Flap);
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera_with_sub("cam-ok"),
                source: live(rx),
                sub: Some(sub),
            }],
            quick(),
        )
        .await;
    for f in frames(0, 3, base()) {
        tx.send(f).unwrap();
    }
    // On demand: a viewer of the sub stream starts the session.
    let _viewer = open_viewer_of(svc.addr, &svc.token, "cam-ok", "?stream=sub").await;
    eventually("the sub was opened", || async {
        opens.load(Ordering::SeqCst) >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(4500)).await;
    let n = opens.load(Ordering::SeqCst);
    svc.shutdown().await.1.unwrap();
    assert!(n <= 3, "{n} sub opens in 4.5 s: a tight reconnect loop");
    let log = capture.text();
    let lines = log
        .lines()
        .filter(|l| l.contains("sub stream connection failed"))
        .count();
    assert!(lines <= 2, "{lines} sub failure lines: {log}");
    assert!(!log.contains("192.0.2.10"), "no host in the log: {log}");
}

/// Many cameras, each with a failing (or hanging) sub session and a healthy main: every main records, every
/// main link stays clean, and the shutdown is clean inside a shrunken deadline (the per-camera sub waits share
/// one deadline, they do not add up: 0.7 s for each would take 14 s).
#[tokio::test(flavor = "multi_thread")]
async fn many_cameras_each_with_a_failing_sub_all_record_and_stop_on_time() {
    const N: usize = 20;
    let site = Site::new();
    let mut txs = Vec::new();
    let mut inputs = Vec::new();
    let mut counters = Vec::new();
    for i in 0..N {
        let (tx, rx) = mpsc::unbounded_channel();
        let (sub, opens) = Adv::new(if i % 2 == 0 {
            Mode_::Fails
        } else {
            Mode_::Hangs
        });
        txs.push(tx);
        counters.push(opens);
        inputs.push(CameraInput {
            registration: None,
            camera: camera_with_sub(&format!("cam-{i}")),
            source: live(rx),
            sub: Some(sub),
        });
    }
    let mut tuning = quick();
    only_the_stop_ends_a_viewer(&mut tuning);
    let svc = site.start(inputs, tuning).await;
    for tx in &txs {
        for f in frames(0, 3, base()) {
            tx.send(f).unwrap();
        }
    }
    // On demand: a viewer of each camera's sub stream starts its session.
    let mut viewers = Vec::new();
    for i in 0..N {
        viewers
            .push(open_viewer_of(svc.addr, &svc.token, &format!("cam-{i}"), "?stream=sub").await);
    }
    eventually("every sub tried", || async {
        counters.iter().all(|c| c.load(Ordering::SeqCst) >= 1)
    })
    .await;
    eventually("every main records", || async { site.files(".part") == N }).await;
    for i in 0..N {
        let path = format!("/api/v1/cameras/cam-{i}");
        eventually(&format!("cam-{i} streams"), || async {
            let (_, c) = svc.get(&path).await;
            c["connection"]["state"] == "streaming"
        })
        .await;
        let (_, c) = svc.get(&path).await;
        assert_eq!(c["connection"]["attempts"], 0, "cam-{i}: {c}");
        assert!(c["connection"]["error_kind"].is_null(), "cam-{i}: {c}");
    }
    let (took, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    assert!(took < Duration::from_secs(8), "{took:?}");
}

/// The first status code of a live request on a fresh HTTP/1 connection from loopback.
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

/// Forwarding headers through the real accept loop: from an untrusted peer every forwarding header makes the
/// client remote; from a trusted proxy the client is the rightmost untrusted `X-Forwarded-For` entry (several
/// lines joined in order), `Forwarded` is not used for the address, and garbage is remote.
#[tokio::test(flavor = "multi_thread")]
#[expect(clippy::too_many_lines, reason = "one table")]
async fn forwarding_headers_are_honoured_only_from_a_trusted_proxy() {
    let trusted = "trusted_proxies = [\"127.0.0.0/8\"]";
    let table: [(&str, &str, &str, u16); 12] = [
        (
            "untrusted, lowercase xff",
            "",
            "x-forwarded-for: 192.168.1.5\r\n",
            403,
        ),
        (
            "untrusted, Forwarded",
            "",
            "Forwarded: for=192.168.1.5\r\n",
            403,
        ),
        (
            "untrusted, X-Real-IP",
            "",
            "X-Real-IP: 192.168.1.5\r\n",
            403,
        ),
        (
            "untrusted, xff loopback",
            "",
            "X-Forwarded-For: 127.0.0.1\r\n",
            403,
        ),
        ("untrusted, empty xff", "", "X-Forwarded-For: \r\n", 403),
        (
            "trusted, spoofed local leftmost, public client",
            trusted,
            "X-Forwarded-For: 192.168.1.5, 203.0.113.9\r\n",
            403,
        ),
        (
            "trusted, spoofed public leftmost, local client",
            trusted,
            "X-Forwarded-For: 203.0.113.9, 192.168.1.5\r\n",
            200,
        ),
        (
            "trusted, two lines, public last",
            trusted,
            "X-Forwarded-For: 192.168.1.5\r\nX-Forwarded-For: 203.0.113.9\r\n",
            403,
        ),
        (
            "trusted, Forwarded only",
            trusted,
            "Forwarded: for=192.168.1.5\r\n",
            403,
        ),
        (
            "trusted, garbage",
            trusted,
            "X-Forwarded-For: banana\r\n",
            403,
        ),
        (
            "trusted, ipv4-mapped public",
            trusted,
            "X-Forwarded-For: ::ffff:203.0.113.9\r\n",
            403,
        ),
        (
            "trusted, link-local v6 local",
            trusted,
            "X-Forwarded-For: fe80::1\r\n",
            200,
        ),
    ];
    for (name, api, headers, want) in table {
        let site = Site::with_net(api, "");
        let (tx, rx) = mpsc::unbounded_channel();
        let svc = site
            .start(
                vec![CameraInput {
                    registration: None,
                    camera: camera("cam-ok", "192.0.2.10"),
                    source: live(rx),
                    sub: None,
                }],
                quick(),
            )
            .await;
        for f in frames(0, 8, base()) {
            tx.send(f).unwrap();
        }
        let got = live_status(svc.addr, &svc.token, headers).await;
        svc.shutdown().await.1.unwrap();
        assert_eq!(got, want, "{name}");
    }
}
