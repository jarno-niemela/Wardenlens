//! The read-idle timeout and the reconnect after it (ADR 0012 5.2, amended by #318).

use std::time::Duration;

use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::SignalSource as _;
use wardenlens_dahua::{SessionError, Step};

use crate::rig::{advance, event, lost, motion, part, paused, rig};

/// A stalled stream: the camera keeps the connection open and says nothing.
#[test]
fn a_stalled_stream_is_closed_after_the_idle_timeout_and_reconnected() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.send(&event("Start", 0)).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        let item = r.item().await;
        assert_eq!(r.time.ms(), 600_000);
        assert_eq!(item, lost(r.now()));
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Timeout(Step::StreamIdle))
        );
        camera.closed().await;
        let ConnectionState::Backoff { until, outage } = r.src.state() else {
            panic!("{:?}", r.src.state())
        };
        assert_eq!((until.as_millis(), outage.attempt), (602_000, 1));
        assert_eq!(r.dials(), 1);
        r.connect().await;
        assert_eq!((r.time.ms(), r.dials()), (602_000, 2));
    });
}

/// Any byte restarts the time, a heartbeat or half a part included; a byte just before the end
/// is early enough.
#[test]
fn every_byte_restarts_the_idle_time() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let time = r.time.clone();
        let (item, ()) = tokio::join!(r.src.next(), async {
            for bytes in [part("Heartbeat"), "\r\n".into(), "--myb".into()] {
                tokio::time::sleep(Duration::from_millis(599_999)).await;
                camera.send(&bytes).await;
            }
            camera.closed().await;
            assert_eq!(time.ms(), 3 * 599_999 + 600_000);
        });
        assert_eq!(item, Ok(lost(r.now())));
        assert_eq!(r.dials(), 1);
    });
}

/// Dropping `next` while it waits loses nothing and does not restart the time.
#[test]
fn a_cancelled_wait_keeps_the_deadline() {
    paused(async {
        let mut r = rig();
        let _camera = r.connect().await;
        for _ in 0..5 {
            let wait = Duration::from_secs(100);
            assert!(tokio::time::timeout(wait, r.src.next()).await.is_err());
        }
        assert_eq!(r.item().await, lost(r.now()));
        assert_eq!(r.time.ms(), 600_000);
    });
}

/// A part that arrives across a cancelled wait is whole afterwards.
#[test]
fn a_cancelled_read_loses_no_bytes() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.send(&event("Start", 0)[..40]).await;
        let wait = Duration::from_millis(1);
        assert!(tokio::time::timeout(wait, r.src.next()).await.is_err());
        camera.send(&event("Start", 0)[40..]).await;
        assert_eq!(r.item().await, motion(true, r.now()));
    });
}

/// A caller that comes back after the deadline still gets what had arrived.
#[test]
fn a_slow_caller_reads_what_has_arrived() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.send(&event("Start", 0)).await;
        advance(700_000).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        assert_eq!(r.dials(), 1);
    });
}
