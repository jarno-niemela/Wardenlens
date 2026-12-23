//! Verifier tests of #317, round 2: refusals at the edges of an attempt, a call cancelled during a
//! write, and an alarm event that contradicts itself.

use std::sync::atomic::Ordering;
use std::time::Duration;

use wardenlens_baichuan::{SessionError, Tag};
use wardenlens_core::events::{SignalSource as _, SignalState, SourceError, SourceItem};

use crate::rig::{NONCE, long, lost, motion, paused, rig, xml};

// ---- refusals ----

/// A camera may refuse from the header of the login and hang up before the rest is written.
#[test]
fn a_refusal_sent_while_the_login_is_still_being_written_is_final() {
    paused(async {
        let mut r = rig();
        r.net.pipe.store(20, Ordering::SeqCst);
        let both = r.with_camera(|mut c| async move {
            let nonce = c.read(1).await;
            let reply = c.nonce_frame(nonce, NONCE);
            c.send(&reply).await;
            let mut head = [0_u8; 20];
            tokio::io::AsyncReadExt::read_exact(&mut c.wire, &mut head)
                .await
                .expect("the start of the login");
            let tag = Tag([head[13], head[14], head[15]]);
            // The first 20 bytes hold the status; that is all the pipe takes.
            c.send(&long(1, 401, head[12], tag, 0).to_bytes()[..20])
                .await;
        });
        let ended = tokio::time::timeout(Duration::from_secs(1), both).await;
        assert!(
            matches!(ended, Ok((Err(SourceError::CredentialsRefused), ()))),
            "{ended:?} {:?}",
            r.src.last_error()
        );
    });
}

/// The camera's own 200 for this login has arrived, so the stray status was not about it.
#[test]
fn a_stray_refusal_does_not_outweigh_an_echoed_200_whose_body_is_cut_off() {
    paused(async {
        let mut r = rig();
        let both = r.with_camera(|mut c| async move {
            let (login, _) = c.until_login().await;
            c.send(&long(1, 401, 250, login.tag, 0).to_bytes()).await;
            c.send(&long(1, 200, login.channel, login.tag, 90).to_bytes())
                .await;
        });
        let ended = tokio::time::timeout(Duration::from_secs(1), both).await;
        assert!(ended.is_err(), "ended for good: {ended:?}");
    });
}

/// `close` promises "the permanent failure it already had"; the refusal was read, only its
/// attempt was cancelled, which is how an owner stops a source.
#[test]
fn a_held_refusal_survives_a_cancelled_next_and_a_close() {
    paused(async {
        let mut r = rig();
        let both = r.with_camera(|mut c| async move {
            let (login, _) = c.until_login().await;
            c.send(&long(1, 401, 250, login.tag, 0).to_bytes()).await;
            std::future::pending::<()>().await;
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(1), both)
                .await
                .is_err()
        );
        r.src.close().await;
        assert_eq!(r.src.next().await, Err(SourceError::CredentialsRefused));
        assert_eq!(r.src.last_error(), Some(&SessionError::LoginRefused(401)));
    });
}

// ---- motion ----

/// Two `status` elements that disagree say neither motion nor no motion.
#[test]
fn an_event_with_two_statuses_does_not_invent_a_stop() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        let body = xml(
            "<AlarmEventList><AlarmEvent><channelId>0</channelId><status>none</status>\
             <status>MD</status></AlarmEvent></AlarmEventList>",
        );
        let push = camera.frame(long(33, 200, 0, Tag::default(), body.len()), &body);
        camera.send(&push).await;
        let next = tokio::time::timeout(Duration::from_millis(10), r.src.next()).await;
        assert!(
            !matches!(&next, Ok(Ok(SourceItem::Signal(s))) if s.state == SignalState::Inactive),
            "{next:?}"
        );
    });
}

/// The camera stopped reading, so the keep-alive cannot be written. A caller that polls with a
/// ticker must still learn that the connection is dead: 30 s idle and 10 s for the write.
#[test]
fn a_blocked_keep_alive_ends_the_connection_for_a_caller_that_cancels() {
    paused(async {
        // The patient caller is the control: it gets `Lost` at 40 s.
        for patience in [1_000, 1] {
            let mut r = rig();
            r.net.pipe.store(20, Ordering::SeqCst);
            let camera = r.connect().await;
            let mut got = None;
            for _ in 0..=(600 / patience) {
                let call = tokio::time::timeout(Duration::from_secs(patience), r.src.next());
                if let Ok(item) = call.await {
                    got = Some((item, r.now()));
                    break;
                }
            }
            drop(camera);
            let (item, at) = got.unwrap_or_else(|| panic!("{patience} s: no `Lost` in 600 s"));
            assert_eq!(item, Ok(lost(at)));
            assert!(at.mono.as_millis() <= 60_000, "{at:?}");
        }
    });
}
