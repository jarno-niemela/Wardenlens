//! Keep-alive, dead connections, reconnects and the clean stop (ADR 0012 5.1, note 7.6, 7.7).

use std::sync::atomic::Ordering;
use std::time::Duration;

use wardenlens_baichuan::{SessionError, Step, Tag};
use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{SignalSource as _, SourceError, SourceItem};

use crate::rig::{PASSWORD, USER, advance, long, lost, motion, paused, rig};

#[test]
fn a_silent_connection_is_closed_after_the_idle_timeout_and_reconnected_with_backoff() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let (item, asked_at) = {
            let time = r.time.clone();
            tokio::join!(r.src.next(), async {
                camera.read(93).await;
                time.ms()
            })
        };
        assert_eq!(asked_at, 30_000);
        assert_eq!(r.time.ms(), 40_000);
        assert_eq!(item, Ok(lost(r.now())));
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Timeout(Step::KeepAliveReply))
        );
        camera.closed().await;
        let ConnectionState::Backoff { until, outage } = r.src.state() else {
            panic!("{:?}", r.src.state())
        };
        assert_eq!((until.as_millis(), outage.attempt), (42_000, 1));
        assert_eq!(r.dials(), 1);
        r.connect().await;
        assert_eq!((r.time.ms(), r.dials()), (42_000, 2));
        assert!(matches!(r.src.state(), ConnectionState::Streaming { .. }));
    });
}

#[test]
fn answered_keep_alives_hold_a_quiet_connection_for_hours() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let time = r.time.clone();
        let (item, ()) = tokio::join!(r.src.next(), async {
            // Past 256, so the message number uses its second byte.
            for n in 1..=300_u64 {
                let ping = camera.read(93).await;
                assert_eq!(time.ms(), n * 30_000);
                camera.reply(ping, 200).await;
            }
            camera.motion(true).await;
        });
        assert_eq!(item, Ok(motion(true, r.now())));
        assert_eq!(r.dials(), 1);
        assert_eq!(r.src.counters().unexpected_messages, 0);
    });
}

#[test]
fn a_keep_alive_answered_with_an_error_ends_the_session() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let (item, ()) = tokio::join!(r.src.next(), async {
            let ping = camera.read(93).await;
            camera.reply(ping, 401).await;
        });
        assert_eq!(item, Ok(lost(r.now())));
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Rejected {
                message: 93,
                status: 401
            })
        );
    });
}

/// Any whole frame restarts the idle time, and also answers a keep-alive that is out.
#[test]
fn a_whole_frame_of_any_id_counts_as_life() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let time = r.time.clone();
        let (item, ()) = tokio::join!(r.src.next(), async {
            tokio::time::sleep(Duration::from_secs(20)).await;
            let noise = long(145, 200, 0, Tag::default(), 0).to_bytes();
            camera.send(&noise).await;
            camera.read(93).await;
            assert_eq!(time.ms(), 50_000);
            camera.send(&noise).await;
            camera.read(93).await;
            assert_eq!(time.ms(), 80_000);
        });
        assert_eq!(item, Ok(lost(r.now())));
        assert_eq!(r.time.ms(), 90_000);
    });
}

#[test]
fn a_dripping_peer_cannot_hold_the_connection() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let frame = {
            let mut f = long(145, 200, 0, Tag::default(), 200_000).to_bytes();
            f.resize(200_024, 0);
            f
        };
        let (item, ()) = tokio::join!(r.src.next(), async {
            use tokio::io::AsyncWriteExt as _;
            for byte in frame {
                if camera.wire.write_all(&[byte]).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("the source read the whole drip");
        });
        assert!(matches!(item, Ok(SourceItem::Lost { .. })));
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Timeout(Step::KeepAliveReply))
        );
        let SourceItem::Lost { at, .. } = item.unwrap() else {
            unreachable!()
        };
        assert_eq!(at.mono.as_millis(), 40_000);
    });
}

#[test]
fn a_slow_caller_reads_what_has_arrived_before_it_asks_for_life() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        // The push arrives while the caller is away far longer than any deadline.
        camera.motion(true).await;
        let arrived = r.time.ms();
        advance(600_000).await;
        assert!(matches!(r.item().await, SourceItem::Signal(_)));
        assert_eq!((r.time.ms(), r.dials()), (arrived + 600_000, 1));
        // It was read before the camera was asked whether it is there: no keep-alive went out.
        drop(r);
        camera.closed().await;
    });
}

#[test]
fn a_connection_that_never_stays_up_backs_off_further_each_time() {
    paused(async {
        let mut r = rig();
        let mut gaps = Vec::new();
        for _ in 0..5 {
            drop(r.connect().await);
            let down = r.time.ms();
            assert_eq!(r.item().await, lost(r.now()));
            let ConnectionState::Backoff { until, .. } = r.src.state() else {
                panic!("{:?}", r.src.state())
            };
            gaps.push(until.as_millis() - down);
        }
        assert_eq!(gaps, [2_000, 3_000, 6_000, 12_000, 22_500]);
        // Once it has been up for 30 s, the next outage starts over.
        let camera = r.connect().await;
        let (item, ()) = tokio::join!(r.src.next(), async {
            tokio::time::sleep(Duration::from_secs(29)).await;
            let mut camera = camera;
            camera.motion(true).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        });
        assert!(matches!(item, Ok(SourceItem::Signal(_))));
        assert_eq!(r.item().await, lost(r.now()));
        assert!(matches!(
            r.src.state(),
            ConnectionState::Backoff { outage, .. } if outage.attempt == 1
        ));
    });
}

#[test]
fn a_camera_that_stops_reading_fails_the_write_after_ten_seconds() {
    paused(async {
        let mut r = rig();
        // Room for the nonce request (20 bytes) but not for a second frame.
        r.net.pipe.store(20, Ordering::SeqCst);
        let both = r.with_camera(|mut c| async move {
            let request = c.read(1).await;
            let reply = c.nonce_frame(request, crate::rig::NONCE);
            c.send(&reply).await;
            // Never reads the login.
            std::future::pending::<()>().await;
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(11), both)
                .await
                .is_err()
        );
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Timeout(Step::Write))
        );
    });
}

/// A dropped `next` left half a keep-alive behind, so the next call ends the connection.
/// One dropped while the answer is awaited costs nothing.
#[test]
fn a_cancelled_keep_alive_write_ends_the_session_on_the_next_call() {
    paused(async {
        let mut r = rig();
        // Room for the first 20 bytes of a keep-alive.
        r.net.pipe.store(20, Ordering::SeqCst);
        let _camera = r.connect().await;
        let call = tokio::time::timeout(Duration::from_secs(31), r.src.next());
        assert!(call.await.is_err());
        assert_eq!(r.item().await, lost(r.now()));
        assert_eq!(r.time.ms(), 31_000);
        assert_eq!(r.src.last_error(), Some(&SessionError::KeepAliveAbandoned));

        let mut r = rig();
        let mut camera = r.connect().await;
        let call = tokio::time::timeout(Duration::from_secs(31), r.src.next());
        assert!(call.await.is_err());
        camera.read(93).await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        assert_eq!((r.dials(), r.src.last_error()), (1, None));
    });
}

#[test]
fn close_logs_out_without_credentials_and_ends_the_source() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(true).await;
        r.src.close().await;
        let (logout, body) = camera.try_read().await.expect("a logout");
        assert_eq!(logout.id, 2);
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("<userVer>1</userVer>"));
        for secret in [USER, PASSWORD, "userName", "password"] {
            assert!(!body.contains(secret), "{body}");
        }
        camera.closed().await;
        // The unread push is not delivered: no more items come.
        for _ in 0..50 {
            advance(60_000).await;
            assert_eq!(r.src.next().await, Err(SourceError::Closed));
        }
        assert_eq!(r.requests(), 1);
    });
}

#[test]
fn close_before_connecting_or_after_a_refusal_opens_nothing() {
    paused(async {
        let mut r = rig();
        r.src.close().await;
        assert_eq!(r.src.next().await, Err(SourceError::Closed));
        assert_eq!(r.requests(), 0);

        let mut r = rig();
        let (item, ()) = r
            .with_camera(|mut c| async move {
                let (login, _) = c.until_login().await;
                c.reply(login, 401).await;
            })
            .await;
        assert_eq!(item, Err(SourceError::CredentialsRefused));
        r.src.close().await;
        assert_eq!(r.src.next().await, Err(SourceError::CredentialsRefused));
    });
}

#[test]
fn close_does_not_wait_for_a_camera_that_stops_reading() {
    paused(async {
        let mut r = rig();
        // Too small for a logout the camera does not read.
        r.net.pipe.store(20, Ordering::SeqCst);
        let _camera = r.connect().await;
        let before = r.time.ms();
        r.src.close().await;
        // The logout does not fit: its second runs out.
        assert_eq!(r.time.ms() - before, 1_000);
        assert_eq!(r.src.next().await, Err(SourceError::Closed));
    });
}

#[test]
fn close_drops_a_signal_that_was_queued_and_not_yet_taken() {
    paused(async {
        let mut r = rig();
        let (item, _camera) = r
            .with_camera(|mut c| async move {
                let subscribe = c.until_subscribe().await;
                c.motion(true).await;
                c.reply(subscribe, 200).await;
                c
            })
            .await;
        assert!(matches!(item, Ok(SourceItem::Connected { .. })));
        r.src.close().await;
        assert_eq!(r.src.next().await, Err(SourceError::Closed));
    });
}
