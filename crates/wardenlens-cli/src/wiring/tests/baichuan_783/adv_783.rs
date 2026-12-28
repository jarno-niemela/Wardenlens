//! Adversary test of #783: attribution and the end of a motion, beside a camera that hangs.

use super::*;

/// One camera accepts the connection and never answers. Two others push motion, in the reverse
/// order of their registration: each event has its own camera, and the stop push ends only the
/// event of the camera that sent it, at the time of that push. The stop of the service is clean
/// although a session is still waiting for its nonce.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_push_ends_the_event_of_its_own_camera_beside_a_hanging_one() {
    tokio::time::timeout(GUARD, async {
        let site = Site::new();
        let parts = Site783::new();
        let (hung, hung_port) = listen().await;
        let (first, first_port) = listen().await;
        let (second, second_port) = listen().await;
        let events = parts.inputs(vec![
            parts.input(
                Protocol::Baichuan,
                "cam-hung",
                (HOST, hung_port),
                Stored::Has,
            ),
            parts.input(Protocol::Baichuan, "cam-1", (HOST, first_port), Stored::Has),
            parts.input(
                Protocol::Baichuan,
                "cam-2",
                (HOST, second_port),
                Stored::Has,
            ),
        ]);
        let svc = start_events(&site, Vec::new(), events).await;
        let mut ws = Ws::connect(svc.addr, &svc.token).await;
        ws.until("snapshot").await;
        let _silent = hung.accept().await.unwrap();
        let mut one = connected(&first).await;
        let mut two = connected(&second).await;
        let mut ids = Vec::new();
        for (peer, camera) in [(&mut two, "cam-2"), (&mut one, "cam-1")] {
            peer.motion(true).await;
            let message = ws.until("event").await;
            assert_eq!(message["change"], "opened", "{message}");
            assert_eq!(message["event"]["camera"], camera);
            ids.push(message["event"]["id"].clone());
        }
        let end = parts.wall.fetch_add(4_000, Ordering::SeqCst) + 4_000;
        two.motion(false).await;
        let ended = loop {
            let message = ws.until("event").await;
            assert_eq!(message["event"]["id"], ids[0], "{message}");
            if !message["event"]["ended_at"].is_null() {
                break message;
            }
        };
        assert_eq!(ended["event"]["camera"], "cam-2");
        assert_eq!(ended["event"]["ended_at"], end, "{ended}");
        eventually("the list agrees", || async {
            let (_, a) = svc.get("/api/v1/events?camera=cam-2").await;
            let (_, b) = svc.get("/api/v1/events?camera=cam-1").await;
            a["events"][0]["ended_at"] == end && b["events"][0]["ended_at"].is_null()
        })
        .await;
        let (_, result) = svc.shutdown().await;
        assert_eq!(result.unwrap(), Stopped::Clean);
    })
    .await
    .expect("hang guard");
}
