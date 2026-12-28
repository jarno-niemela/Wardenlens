//! The Dahua CGI source through `run` (#784): a fake camera on loopback behind the real egress
//! connector; the real driver, engine, index and router. Synthetic data only.

use std::sync::atomic::Ordering;

use wardenlens_core::events::{EnginePolicy, EventSource};
use wardenlens_core::time::DurationMs;

use super::baichuan_783::{
    Failure, GUARD, HOST, PASSWORD, Protocol, Site783, Stored, USER, isolated, listen,
};
use super::events_315::Ws;
use super::*;
use crate::test_support::cgi_peer::Peer;
use crate::test_support::{ThreadLog, guarded};

/// Acceptance: a motion start and stop is one event on the event socket and in the list route,
/// stamped by the injected clock, and no log line has the camera's host, login or display name.
/// The engine's hold is zero, so the stop closes the event without a wait.
#[test]
fn a_motion_start_and_stop_is_one_event_on_the_socket_and_in_the_list() {
    guarded(false, || async {
        let log = ThreadLog::start();
        let site = Site::new();
        let (camera, port) = listen().await;
        let parts = Site783::new();
        let source = parts.input(Protocol::Cgi, "cam-cgi", (HOST, port), Stored::Has);
        assert_eq!(source.channel, EventSource::Cgi);
        let mut tuning = quick();
        tuning.events.policy =
            EnginePolicy::new(DurationMs::from_secs(0), DurationMs::from_secs(60)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let events = parts.inputs(vec![source]);
        let none: Vec<CameraInput<Fake>> = Vec::new();
        let svc = site.start_events(none, events, tuning, listener, addr, StatvfsUsage);
        let mut ws = Ws::connect(svc.addr, &svc.token).await;
        ws.until("snapshot").await;

        let mut peer = Peer::new(camera.accept().await.unwrap().0);
        peer.login_of(USER, PASSWORD).await;
        peer.accept().await;
        let started = parts.wall.load(Ordering::SeqCst);
        peer.motion(true, 0).await;
        let opened = ws.until("event").await;
        assert_eq!(opened["change"], "opened");
        assert_eq!(opened["event"]["camera"], "cam-cgi");
        assert_eq!(opened["event"]["kind"], "motion");
        assert_eq!(opened["event"]["sources"], serde_json::json!(["cgi"]));
        assert_eq!(opened["event"]["started_at"], started);
        let ended = parts.wall.fetch_add(7_000, Ordering::SeqCst) + 7_000;
        peer.motion(false, 0).await;
        let closed = ws.until("event").await;
        assert_eq!(closed["change"], "closed");
        assert_eq!(closed["event"]["id"], opened["event"]["id"]);
        assert_eq!(closed["event"]["ended_at"], ended);
        eventually("the one event is listed, closed", || async {
            let (status, body) = svc.get("/api/v1/events?camera=cam-cgi").await;
            status == 200
                && body["events"].as_array().is_some_and(|e| {
                    e.len() == 1
                        && e[0]["id"] == opened["event"]["id"]
                        && e[0]["started_at"] == started
                        && e[0]["ended_at"] == ended
                })
        })
        .await;

        let stop = tokio::spawn(svc.shutdown());
        assert!(peer.read().await.is_none(), "the connection is closed");
        let (_, result) = stop.await.unwrap();
        assert_eq!(result.unwrap(), Stopped::Clean);
        let text = log.text();
        assert!(text.contains("camera=cam-cgi"), "{text}");
        for private in [HOST, USER, PASSWORD, "Test camera"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
    });
}

/// Acceptance: whatever happens to the CGI source of a camera, that camera records and its live
/// view runs, and the events of another camera keep coming.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_source_touches_neither_recording_nor_live_view_nor_other_events() {
    for failure in Failure::ALL {
        tokio::time::timeout(GUARD, isolated(Protocol::Cgi, failure))
            .await
            .unwrap_or_else(|_| panic!("{failure:?} did not finish"));
    }
}
