//! Adversary round 3 for #302: the on-demand sub session behind the live WebSocket (#304, with #522's
//! re-validation) as `run` wires it, through the real accept loop. Fake sources, temporary volumes and loopback
//! sockets only; a hand-written WebSocket client (no extra dependency).

use super::live_302::{GUARD, Script, Src, base, camera_with_sub, open_viewer, read_head};
use super::*;

/// A WebSocket upgrade of `/api/v1/cameras/{camera}/live/ws{query}` with the bearer token and the subprotocol.
async fn open_ws(addr: SocketAddr, token: &str, camera: &str, query: &str) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /api/v1/cameras/{camera}/live/ws{query} HTTP/1.1\r\nHost: x\r\n\
         Authorization: Bearer {token}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: wardenlens.v1\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    s
}

/// One server frame (unmasked, FIN assumed): opcode and payload. `buf` carries bytes already read.
async fn read_frame(s: &mut TcpStream, buf: &mut Vec<u8>) -> Option<(u8, Vec<u8>)> {
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        if buf.len() >= 2 {
            let op = buf[0] & 0x0f;
            let short = usize::from(buf[1] & 0x7f);
            let (len, head) = match short {
                126 if buf.len() >= 4 => (usize::from(u16::from_be_bytes([buf[2], buf[3]])), 4),
                127 if buf.len() >= 10 => (
                    usize::try_from(u64::from_be_bytes(buf[2..10].try_into().unwrap())).unwrap(),
                    10,
                ),
                126 | 127 => (usize::MAX, 0),
                n => (n, 2),
            };
            if len != usize::MAX && buf.len() >= head + len {
                let payload = buf[head..head + len].to_vec();
                buf.drain(..head + len);
                return Some((op, payload));
            }
        }
        let n = tokio::time::timeout(GUARD, s.read(&mut chunk))
            .await
            .expect("a frame")
            .ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Reads frames until a text frame; returns it (or `None` at EOF).
async fn next_text(s: &mut TcpStream, buf: &mut Vec<u8>) -> Option<String> {
    loop {
        let (op, payload) = read_frame(s, buf).await?;
        if op == 1 {
            return Some(String::from_utf8(payload).unwrap());
        }
    }
}

/// A camera with a sub path whose sub source delivers 8 frames once opened; the main source gets 8 frames too.
struct SubService {
    svc: Running_,
    subs: LiveProbe,
    _tx: mpsc::UnboundedSender<Frame>,
    _sub_tx: mpsc::UnboundedSender<Frame>,
}

async fn sub_service(site: &Site) -> SubService {
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub_tx, sub_rx) = mpsc::unbounded_channel();
    let subs: LiveProbe = Arc::default();
    let mut tuning = quick();
    tuning.sub_probe = Some(Arc::clone(&subs));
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
    SubService {
        svc,
        subs,
        _tx: tx,
        _sub_tx: sub_tx,
    }
}

fn sub_viewers(subs: &LiveProbe) -> usize {
    subs.lock()
        .unwrap()
        .iter()
        .map(wardenlens_live::HubHandle::subscriber_count)
        .sum()
}

/// The live WebSocket in `run`: a camera with a sub path is served the sub stream by default (`init` says
/// `sub`), from the on-demand session the upgrade started; a client that goes away releases its subscription
/// (and with it the lease), so the session is left to linger out.
#[tokio::test(flavor = "multi_thread")]
async fn the_live_ws_defaults_to_the_on_demand_sub_session_and_releases_it_on_close() {
    let site = Site::new();
    let f = sub_service(&site).await;
    assert!(
        f.subs.lock().unwrap().is_empty(),
        "opened with nobody watching"
    );
    let mut s = open_ws(f.svc.addr, &f.svc.token, "cam-ok", "").await;
    let (status, head, mut rest) = read_head(&mut s).await;
    assert_eq!(status, 101, "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("sec-websocket-protocol: wardenlens.v1"),
        "{head}"
    );
    let init = next_text(&mut s, &mut rest)
        .await
        .expect("the init message");
    assert!(init.contains("\"type\":\"init\""), "{init}");
    assert!(init.contains("\"stream\":\"sub\""), "{init}");
    assert_eq!(f.subs.lock().unwrap().len(), 1, "one sub session");
    assert_eq!(sub_viewers(&f.subs), 1);
    drop(s);
    eventually(
        "the closed socket's sub subscription is released",
        || async { sub_viewers(&f.subs) == 0 },
    )
    .await;
    f.svc.shutdown().await.1.unwrap();
}

/// A live WebSocket and a live HTTP response, both on the SUB stream, held across shutdown: the sub session
/// stops with the ingest token at the same moment as the HTTP stop fires, and the viewers must still be told
/// `shutdown` (WS `end` `shutdown` then `1001`; HTTP `wlnd` 5), not `source_lost`, and the stop is clean.
/// Repeated, since the two stops race.
#[tokio::test(flavor = "multi_thread")]
async fn sub_viewers_held_across_shutdown_are_told_shutdown() {
    for round in 0..5 {
        let site = Site::new();
        let f = sub_service(&site).await;
        let mut ws = open_ws(f.svc.addr, &f.svc.token, "cam-ok", "?stream=sub").await;
        let (status, head, mut ws_buf) = read_head(&mut ws).await;
        assert_eq!(status, 101, "{head}");
        let init = next_text(&mut ws, &mut ws_buf).await.unwrap();
        assert!(init.contains("\"stream\":\"sub\""), "{init}");
        let mut http = open_viewer(f.svc.addr, &f.svc.token, "?stream=sub").await;
        let (status, head, mut body) = read_head(&mut http).await;
        assert_eq!(status, 200, "{head}");
        let http_reader = tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = http.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body
        });
        let ws_reader = tokio::spawn(async move {
            let mut texts = Vec::new();
            let mut close = None;
            while let Some((op, payload)) = read_frame(&mut ws, &mut ws_buf).await {
                match op {
                    1 => texts.push(String::from_utf8(payload).unwrap()),
                    8 => {
                        close = payload.get(..2).map(|c| u16::from_be_bytes([c[0], c[1]]));
                        break;
                    }
                    _ => {}
                }
            }
            (texts, close)
        });
        let (_, result) = f.svc.shutdown().await;
        assert_eq!(result.unwrap(), Stopped::Clean, "round {round}");
        let body = tokio::time::timeout(GUARD, http_reader)
            .await
            .unwrap()
            .unwrap();
        // Chunked: the last chunk carries the `wlnd` box.
        let wlnd = [0u8, 0, 0, 9, b'w', b'l', b'n', b'd', 5];
        assert!(
            body.windows(wlnd.len()).any(|w| w == wlnd),
            "round {round}: the HTTP sub stream did not end with wlnd 5 ({} bytes)",
            body.len()
        );
        let (texts, close) = tokio::time::timeout(GUARD, ws_reader)
            .await
            .unwrap()
            .unwrap();
        assert!(
            texts
                .last()
                .is_some_and(|t| t.contains("\"reason\":\"shutdown\"")),
            "round {round}: {texts:?}"
        );
        assert_eq!(close, Some(1001), "round {round}");
    }
}

/// Several cameras, each with a sub stream that refuses every open and a healthy main. Concurrent default live
/// WebSocket requests (one per camera, plus extra on one camera) each wait at most `live.sub_start_secs` (8 s)
/// and answer `503` with `Retry-After: 5`, in parallel (one camera's cold start does not queue behind another's);
/// the waits held live slots that are all given back: afterwards a main-stream socket upgrades.
#[tokio::test(flavor = "multi_thread")]
async fn failing_sub_sessions_answer_503_in_parallel_and_hold_no_slot_after() {
    let site = Site::new();
    let ids = ["cam-a", "cam-b", "cam-c", "cam-d"];
    let mut cameras = Vec::new();
    let mut txs = Vec::new();
    for id in ids {
        let (tx, rx) = mpsc::unbounded_channel();
        for f in frames(0, 8, base()) {
            tx.send(f).unwrap();
        }
        txs.push(tx);
        cameras.push(CameraInput {
            camera: camera_with_sub(id),
            source: Src::live(rx),
            sub: Some(Src::new(Script::Fails).0),
        });
    }
    let svc = site.start(cameras, quick()).await;
    let started = std::time::Instant::now();
    let mut waits = Vec::new();
    // 4 cameras x 4 requests = 16: exactly the per-principal live cap, so none is refused for the cap.
    for id in ids {
        for _ in 0..4 {
            let (addr, token) = (svc.addr, svc.token.clone());
            waits.push(tokio::spawn(async move {
                let mut s = open_ws(addr, &token, id, "").await;
                let (status, head, _) = read_head(&mut s).await;
                (status, head)
            }));
        }
    }
    for w in waits {
        let (status, head) = w.await.unwrap();
        assert_eq!(status, 503, "{head}");
        assert!(
            head.to_ascii_lowercase().contains("retry-after: 5"),
            "{head}"
        );
    }
    let took = started.elapsed();
    // Measured cost bound: one cold-start wait is 8 s; serialised they would take 4 x 8 s or more.
    assert!(
        took < Duration::from_secs(24),
        "the cold starts were serialised: {took:?}"
    );
    // Every slot was given back: 16 main-stream sockets upgrade (the per-principal cap).
    let mut sockets = Vec::new();
    for n in 0..16 {
        let id = ids[n % ids.len()];
        let mut s = open_ws(svc.addr, &svc.token, id, "?stream=main").await;
        let (status, head, _) = read_head(&mut s).await;
        assert_eq!(status, 101, "socket {n}: {head}");
        sockets.push(s);
    }
    drop(sockets);
    let (_, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
}

/// Clients that ask for the sub stream over the WebSocket and vanish before or right after the `101` (the
/// upgrade callback may never run): the subscription made before the upgrade, and the sub lease in it, is
/// released either way; nothing keeps the on-demand session's viewer count up.
#[tokio::test(flavor = "multi_thread")]
async fn a_ws_client_that_vanishes_around_the_upgrade_releases_the_sub_subscription() {
    let site = Site::new();
    let f = sub_service(&site).await;
    // A viewer that stays, so the session is up and the vanishing ones join it at once.
    let mut keep = open_ws(f.svc.addr, &f.svc.token, "cam-ok", "").await;
    let (status, head, _) = read_head(&mut keep).await;
    assert_eq!(status, 101, "{head}");
    assert_eq!(sub_viewers(&f.subs), 1);
    for _ in 0..8 {
        // Gone before the answer.
        drop(open_ws(f.svc.addr, &f.svc.token, "cam-ok", "").await);
        // Gone right after the head, without a close frame.
        let mut s = open_ws(f.svc.addr, &f.svc.token, "cam-ok", "?stream=sub").await;
        let (status, head, _) = read_head(&mut s).await;
        assert_eq!(status, 101, "{head}");
        drop(s);
    }
    eventually("only the staying viewer is subscribed", || async {
        sub_viewers(&f.subs) == 1
    })
    .await;
    assert_eq!(f.subs.lock().unwrap().len(), 1, "one session throughout");
    drop(keep);
    eventually("the last viewer released", || async {
        sub_viewers(&f.subs) == 0
    })
    .await;
    f.svc.shutdown().await.1.unwrap();
}
