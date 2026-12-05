//! #302: the live route through the real accept loop, as `run` wires it: the connection's abort handle, the
//! client classifier from the config, the camera's streams reaching their own hubs, and the stop reaching a
//! live response held across shutdown.

use wardenlens_core::live::ClientClass::{Local, Remote};
use wardenlens_core::live::{LiveError, LiveLimits, LiveLimitsInput, LiveSource, Mode, Stream};
use wardenlens_ingest::SupervisorConfig;

use hyper_util::rt::{TokioExecutor, TokioIo};

use super::super::live::{Hubs, SubCamera, SubSessions, SubSpec};
use super::live_302::{GUARD, Src, base, camera_with_sub, open_viewer};
use super::*;
use axum::body::Body as AxumBody;
use axum::http::Request;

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

/// Reads the head of a response; the status, the head text and what followed it in the same reads.
async fn read_head(s: &mut TcpStream) -> (u16, String, Vec<u8>) {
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

/// A camera WITH a sub path, through the real accept loop: no `stream` parameter and `?stream=sub` both serve
/// the sub stream (the API's default for such a camera) and `?stream=main` the main one, each named in
/// `Wardenlens-Live-Stream`. The sub hub is wired to the router: without it the default answers `404`.
#[tokio::test(flavor = "multi_thread")]
async fn a_camera_with_a_sub_path_is_served_on_both_streams() {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let table = [
        ("", "sub"),
        ("?stream=sub", "sub"),
        ("?stream=main", "main"),
    ];
    // One sub source per request: each starts (or joins) the camera's on-demand session; the session reads the
    // one channel, which a first open takes.
    let (sub_tx, sub_rx) = mpsc::unbounded_channel();
    let svc = site
        .start(
            vec![CameraInput {
                camera: camera_with_sub("cam-ok"),
                source: Src::live(rx),
                sub: Some(Src::live(sub_rx)),
            }],
            quick(),
        )
        .await;
    for f in frames(0, 8, base()) {
        tx.send(f).unwrap();
        sub_tx.send(frames(0, 8, base()).remove(0)).ok();
    }
    for f in frames(1, 7, base()) {
        sub_tx.send(f).unwrap();
    }
    for (query, want) in table {
        let mut s = open_viewer(svc.addr, &svc.token, query).await;
        let (status, head, _) = read_head(&mut s).await;
        assert_eq!(status, 200, "{query:?}: {head}");
        let stream = head
            .lines()
            .find_map(|l| l.strip_prefix("wardenlens-live-stream: "))
            .map(str::trim);
        assert_eq!(stream, Some(want), "{query:?}: {head}");
    }
    svc.shutdown().await.1.unwrap();
}

/// A live response held across shutdown ends with the `wlnd` box, code 5 (shutdown), and the shutdown is clean:
/// the live stop signal fires with the HTTP server's stop.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_response_held_across_shutdown_ends_with_wlnd_5() {
    let site = Site::new();
    let (svc, _tx) = live_service(&site).await;
    let mut s = open_viewer(svc.addr, &svc.token, "?stream=main").await;
    let (status, _, mut body) = read_head(&mut s).await;
    assert_eq!(status, 200);
    let reader = tokio::spawn(async move {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = s.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body
    });
    let (took, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    assert!(took < Duration::from_secs(10), "{took:?}");
    let body = tokio::time::timeout(GUARD, reader).await.unwrap().unwrap();
    let wlnd = [0u8, 0, 0, 9, b'w', b'l', b'n', b'd', 5];
    assert!(
        body.windows(wlnd.len()).any(|w| w == wlnd),
        "no wlnd 5 at the end of the stream ({} bytes)",
        body.len()
    );
}

/// The router's live source maps (camera, stream) to the right hub and refuses the rest with the cause: an
/// unknown camera, a camera with no sub session. Table over every combination; the viewer lands on the named
/// hub only, and a sub viewer holds a lease (released when its subscription is dropped).
#[tokio::test]
async fn the_live_source_routes_each_camera_and_stream_to_its_own_hub() {
    use wardenlens_core::catalogue::StreamRole;

    let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
    let main_hub = |id: &str| {
        let hub = wardenlens_live::LiveHub::new(
            CameraId::new(id).unwrap(),
            StreamRole::Main,
            limits,
            InstantClock::new(),
        );
        for f in frames(0, 3, base()) {
            hub.publish(f);
        }
        hub
    };
    let (a_main, b_main) = (main_hub("cam-a"), main_hub("cam-b"));
    let (sub_tx, sub_rx) = mpsc::unbounded_channel();
    for f in frames(0, 8, base()) {
        sub_tx.send(f).unwrap();
    }
    let sessions: super::super::LiveProbe = Arc::default();
    let spec = SubSpec::new(
        CameraId::new("cam-a").unwrap(),
        Src::live(sub_rx),
        limits,
        SupervisorConfig::default(),
        1,
        CancelToken::new(),
    )
    .with_probe(Some(Arc::clone(&sessions)));
    let (a_sub, _actor) = SubCamera::spawn(spec);
    let hubs = Hubs::new(
        [
            (CameraId::new("cam-a").unwrap(), a_main.handle()),
            (CameraId::new("cam-b").unwrap(), b_main.handle()),
        ],
        SubSessions::new([(CameraId::new("cam-a").unwrap(), a_sub.clone())]),
    );
    // (camera, stream, the hub that gets the viewer: 0 a-main, 1 a-sub, 2 b-main; or the refusal)
    let table = [
        ("cam-a", Stream::Main, Ok(0)),
        ("cam-a", Stream::Sub, Ok(1)),
        ("cam-b", Stream::Main, Ok(2)),
        ("cam-b", Stream::Sub, Err(LiveError::NoSuchStream)),
        ("cam-c", Stream::Main, Err(LiveError::NoSuchCamera)),
        ("cam-c", Stream::Sub, Err(LiveError::NoSuchCamera)),
    ];
    let counts = |sessions: &super::super::LiveProbe| {
        let sub = sessions
            .lock()
            .unwrap()
            .last()
            .map_or(0, wardenlens_live::HubHandle::subscriber_count);
        [a_main.subscriber_count(), sub, b_main.subscriber_count()]
    };
    for (camera, stream, want) in table {
        let id = CameraId::new(camera).unwrap();
        let before = counts(&sessions);
        let got = LiveSource::subscribe(&hubs, &id, stream, Mode::All).await;
        let after = counts(&sessions);
        match (got, want) {
            (Ok(_held), Ok(n)) => {
                for i in 0..3 {
                    assert_eq!(
                        after[i],
                        before[i] + usize::from(i == n),
                        "{camera} {stream:?}: hub {i}"
                    );
                }
                assert_eq!(a_sub.leases(), usize::from(n == 1), "{camera} {stream:?}");
            }
            (Err(got), Err(want)) => assert_eq!(got, want, "{camera} {stream:?}"),
            (got, want) => panic!("{camera} {stream:?}: {:?} vs {want:?}", got.map(|_| ())),
        }
        // The subscription was dropped at the end of the arm: its lease goes with it.
        tokio::task::yield_now().await;
        assert_eq!(
            a_sub.leases(),
            0,
            "{camera} {stream:?}: a lease outlived its subscription"
        );
    }
}
