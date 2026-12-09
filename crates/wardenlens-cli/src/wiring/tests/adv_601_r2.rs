//! #601 round 2 adversary, through `run`: `Ok(Stopped::Clean)` means the index file reopens at
//! once, whatever the API was doing at the stop; and a routine restart with a browser's events
//! socket open is still clean (exit 0), not `IndexBusyAtShutdown`. Synthetic sites, loopback.

use super::*;

/// Opens `/api/v1/events/ws` and reads the `101` head; then the peer goes silent (it never
/// reads again and never answers the server's close), like a suspended browser tab.
async fn silent_events_socket(addr: SocketAddr, token: &str) -> TcpStream {
    let mut io = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /api/v1/events/ws HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    io.write_all(req.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(30), io.read(&mut byte))
            .await
            .expect("hang guard: the upgrade reply")
            .unwrap();
        assert_eq!(n, 1, "closed before the upgrade reply");
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    io
}

/// A browser on the Recent page at a restart: its events socket holds the index (the
/// re-validation reads credentials through it). The stop closes the socket, and the restart is
/// clean and the file reopens; a silent peer must not turn a routine restart into exit 1.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_events_socket_open_at_the_stop_still_gives_a_clean_stop_and_a_reopenable_index() {
    let site = Site::new();
    let svc = site.start(Vec::<CameraInput<Fake>>::new(), quick()).await;
    let socket = silent_events_socket(svc.addr, &svc.token).await;
    let (_, result) = svc.shutdown().await;
    assert!(matches!(result, Ok(Stopped::Clean)), "{result:?}");
    let reopened = Index::open(site.config.database_path());
    assert!(reopened.is_ok(), "{:?}", reopened.err());
    drop(socket);
}

/// Requests in flight at the stop (index reads on the blocking pool, connections mid-response):
/// whatever the interleaving, the answer is either `Clean` with the file reopenable at once, or
/// an error. Never `Clean` with the index still open. Several rounds, each its own site.
#[tokio::test(flavor = "multi_thread")]
async fn requests_in_flight_at_the_stop_never_give_clean_with_the_index_still_open() {
    for round in 0..6 {
        let site = Site::new();
        let svc = site.start(Vec::<CameraInput<Fake>>::new(), quick()).await;
        let addr = svc.addr;
        let token = svc.token.clone();
        let mut load = Vec::new();
        for _ in 0..24 {
            let token = token.clone();
            load.push(tokio::spawn(async move {
                for _ in 0..20 {
                    let Ok(mut s) = TcpStream::connect(addr).await else {
                        return;
                    };
                    let req = format!(
                        "GET /api/v1/storage HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
                    );
                    if s.write_all(req.as_bytes()).await.is_err() {
                        return;
                    }
                    let mut buf = Vec::new();
                    let _ = s.read_to_end(&mut buf).await;
                }
            }));
        }
        // Let some requests start; the outcome is judged whatever ran.
        let _ = svc.get("/api/v1/recordings").await;
        let (_, result) = svc.shutdown().await;
        if matches!(result, Ok(Stopped::Clean)) {
            let reopened = Index::open(site.config.database_path());
            assert!(
                reopened.is_ok(),
                "round {round}: Clean, but the index did not reopen: {:?}",
                reopened.err()
            );
        }
        for l in load {
            let _ = l.await;
        }
    }
}

/// With no client at all, every holder of the index is joined by `shut_down` (the router with
/// the HTTP task, the event service, the storage thread): nothing should be left to wait for, so
/// even a zero `index_drain` is a clean stop. A holder released only after the joins (an
/// unjoined task) would show up here as `IndexBusyAtShutdown`.
#[tokio::test(flavor = "multi_thread")]
async fn an_idle_service_stops_clean_with_no_index_drain_at_all() {
    for round in 0..5 {
        let site = Site::new();
        let mut tuning = quick();
        tuning.index_drain = Duration::ZERO;
        let svc = site.start(Vec::<CameraInput<Fake>>::new(), tuning).await;
        let (status, _) = svc.get("/api/v1/storage").await;
        assert_eq!(status, 200);
        let (_, result) = svc.shutdown().await;
        assert!(
            matches!(result, Ok(Stopped::Clean)),
            "round {round}: {result:?}"
        );
        assert!(Index::open(site.config.database_path()).is_ok());
    }
}
