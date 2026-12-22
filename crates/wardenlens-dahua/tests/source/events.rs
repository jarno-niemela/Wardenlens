//! From parts to signals (ADR 0007 section 7, note 5 to 8).

use std::sync::atomic::Ordering;

use wardenlens_core::events::{SignalSource as _, SourceError, SourceItem};
use wardenlens_dahua::{SessionError, Target};

use crate::rig::{Camera, WALL0, cam, event, lost, motion, part, paused, rig, rig_for, target};

async fn send_all(camera: &mut Camera, parts: &[String]) {
    camera.send(&parts.concat()).await;
}

#[test]
fn start_and_stop_become_active_and_inactive_at_their_arrival() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        for on in [true, false, true] {
            crate::rig::advance(700).await;
            // No following delimiter: the event is not held back (note 4.1).
            camera
                .send(&event(if on { "Start" } else { "Stop" }, 0))
                .await;
            let item = r.item().await;
            assert_eq!(item, motion(on, r.now()));
        }
    });
}

/// Everything else on the stream is counted and yields nothing.
#[test]
fn only_changes_of_the_motion_level_of_the_channel_are_signals() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        send_all(
            &mut camera,
            &[
                part("Heartbeat"),
                part("Code=VideoMotionInfo;action=State;index=0"),
                part("Code=RtspSessionDisconnect;action=Start;index=0"),
                part("Code=RtspSessionDisconnect;action=Stop;index=0"),
                part("Code=CrossLineDetection;action=Start;index=0"),
                part("Code=VideoMotion;action=Pulse;index=0"),
                event("Start", 1),
                event("Stop", 1),
                event("Start", 0),
                event("Start", 0),
                event("Stop", 1),
                part("Code=VideoMotion;action=Stop"),
                event("Stop", 0),
                event("Start", 0),
            ],
        )
        .await;
        for on in [true, false, true] {
            let item = r.item().await;
            assert_eq!(item, motion(on, r.now()));
        }
        let c = r.src.counters();
        assert_eq!((c.parts, c.malformed_parts), (14, 1));
        assert_eq!((c.ignored_events, c.other_channel_events), (5, 3));
    });
}

#[test]
fn the_channel_of_the_target_is_the_index_that_counts() {
    paused(async {
        let two = Target::new(
            cam(),
            wardenlens_core::camera::Host::new(crate::rig::HOST).unwrap(),
            std::num::NonZeroU16::new(8080).unwrap(),
            2,
        );
        let mut r = rig_for(two);
        let mut camera = r.connect().await;
        send_all(&mut camera, &[event("Start", 0), event("Start", 2)]).await;
        let item = r.item().await;
        assert_eq!(item, motion(true, r.now()));
        assert_eq!(r.src.counters().other_channel_events, 1);
        assert_ne!(format!("{:?}", target()), "");
    });
}

/// The connection ends during a motion: `Lost`, no made-up stop. The level is forgotten, so the
/// first event of the next connection is reported whatever it says.
#[test]
fn a_connection_that_ends_during_a_motion_yields_lost_and_forgets_the_level() {
    paused(async {
        for next in [true, false] {
            let mut r = rig();
            let mut camera = r.connect().await;
            camera.send(&event("Start", 0)).await;
            assert_eq!(r.item().await, motion(true, r.now()));
            drop(camera);
            assert_eq!(r.item().await, lost(r.now()));
            assert_eq!(r.src.last_error(), Some(&SessionError::PeerClosed));
            let mut camera = r.connect().await;
            camera
                .send(&event(if next { "Start" } else { "Stop" }, 0))
                .await;
            assert_eq!(r.item().await, motion(next, r.now()));
        }
    });
}

/// What arrived before the failure is yielded before the `Lost`: a stop in the last bytes counts.
#[test]
fn signals_in_the_same_bytes_as_the_failure_come_first() {
    paused(async {
        for (tail, want) in [
            ("--myboundary--\r\n", SessionError::StreamEnded),
            (
                "--myboundaryX\r\n",
                SessionError::Stream(wardenlens_dahua::Error::MalformedDelimiter),
            ),
        ] {
            let mut r = rig();
            let mut camera = r.connect().await;
            let bytes = event("Start", 0) + &event("Stop", 0) + tail;
            camera.send(&bytes).await;
            assert_eq!(r.item().await, motion(true, r.now()));
            assert_eq!(r.item().await, motion(false, r.now()));
            assert_eq!(r.item().await, lost(r.now()));
            assert_eq!(r.src.last_error(), Some(&want));
        }
    });
}

/// A stop that cannot be stamped is dropped and counted, and the next one is not taken for a
/// repetition.
#[test]
fn a_wrong_wall_clock_does_not_lose_the_next_stop() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.send(&event("Start", 0)).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        r.time.wall_base.store(0, Ordering::SeqCst);
        camera.send(&event("Start", 0)).await;
        camera.send(&event("Stop", 0)).await;
        let wait = std::time::Duration::from_millis(1);
        assert!(tokio::time::timeout(wait, r.src.next()).await.is_err());
        assert_eq!(r.src.counters().unstamped_signals, 1);
        r.time.wall_base.store(WALL0, Ordering::SeqCst);
        // The dropped stop is forgotten with the start before it, so a start is news too.
        camera.send(&event("Start", 0)).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        camera.send(&event("Stop", 0)).await;
        assert_eq!(r.item().await, motion(false, r.now()));
        // `Lost` is stamped with the nearest valid time instead.
        r.time.wall_base.store(0, Ordering::SeqCst);
        drop(camera);
        assert!(matches!(r.item().await, SourceItem::Lost { at, .. }
            if at.wall == wardenlens_core::time::UnixMs::MIN));
    });
}

/// Some firmware sends the body in HTTP chunks or echoes its head into it (note 3.3, Q3).
#[test]
fn a_chunked_body_and_an_echoed_head_are_read_alike() {
    paused(async {
        let mut r = rig();
        let (item, mut camera) = r
            .with_camera(|mut c| async move {
                c.until_login().await;
                c.send(&crate::rig::OK.replace("Pragma: no-cache", "Transfer-Encoding: chunked"))
                    .await;
                c
            })
            .await;
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        let body = crate::rig::OK.to_owned() + &event("Start", 0);
        let (a, b) = body.split_at(150);
        for piece in [a, b] {
            camera
                .send(&format!("{:x}\r\n{piece}\r\n", piece.len()))
                .await;
        }
        assert_eq!(r.item().await, motion(true, r.now()));
    });
}

#[test]
fn close_ends_the_source_and_the_connection() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let bytes = event("Start", 0) + &event("Stop", 0);
        camera.send(&bytes).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        // The stop is queued; a closed source yields nothing more.
        r.src.close();
        camera.closed().await;
        for _ in 0..2 {
            assert_eq!(r.src.next().await, Err(SourceError::Closed));
        }
        assert_eq!(r.requests(), 1);
        // A permanent failure keeps its name.
        let mut r = rig();
        r.set_policy(crate::rig::Policy::DenyMode);
        assert_eq!(r.src.next().await, Err(SourceError::EgressDenied));
        r.src.close();
        assert_eq!(r.src.next().await, Err(SourceError::EgressDenied));
    });
}
