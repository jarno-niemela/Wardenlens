//! Verifier tests of #317, round 1: logins the camera never confirms, refusals the source does
//! not see, and stops it loses.

#![expect(
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns"
)]

use std::future::Future;
use std::time::Duration;

use wardenlens_baichuan::{SessionError, Step, Tag};
use wardenlens_core::events::{SignalSource as _, SignalState, SourceError, SourceItem};

use crate::rig::{Camera, Rig, advance, long, motion, paused, rig, xml};

/// Runs the source for `secs` against a camera that treats every connection with `script`.
/// Returns how many connections (each carrying one login) were made and what `next` yielded last.
async fn logins_within<F: Future<Output = ()>>(
    r: &mut Rig,
    secs: u64,
    script: impl Fn(Camera) -> F,
) -> (usize, Option<Result<SourceItem, SourceError>>) {
    let end = r.time.ms() + secs * 1_000;
    let mut ended = None;
    while r.time.ms() < end && ended.is_none() {
        let left = Duration::from_millis(end - r.time.ms());
        let step = tokio::time::timeout(left, r.until_script_done(&script)).await;
        if let Ok(Some(item)) = step {
            ended = Some(item);
        }
    }
    (r.dials(), ended)
}

impl Rig {
    /// One connection and its script, with `next` running; `Some` when `next` returned.
    async fn until_script_done<F: Future<Output = ()>>(
        &mut self,
        script: &impl Fn(Camera) -> F,
    ) -> Option<Result<SourceItem, SourceError>> {
        let level = self.level;
        let (src, cameras) = self.parts();
        let camera = async {
            loop {
                let wire = cameras.recv().await.expect("a connection");
                script(Camera::over(wire, level)).await;
            }
        };
        tokio::select! {
            item = src.next() => Some(item),
            () = camera => None,
        }
    }
}

// ---- a refusal the camera did send ----

/// 64 whole frames in the second of the refusal: the 401 is over the rate and dropped unread.
#[test]
fn a_refusal_behind_a_burst_of_frames_is_still_a_refusal() {
    paused(async {
        let mut r = rig();
        let (logins, ended) = logins_within(&mut r, 3_600, |mut c| async move {
            let (login, _) = c.until_login().await;
            let mut bytes = long(145, 200, 0, Tag::default(), 0).to_bytes().repeat(64);
            bytes.extend(long(1, 401, login.channel, login.tag, 0).to_bytes());
            c.send(&bytes).await;
            c.closed().await;
        })
        .await;
        assert_eq!(
            (logins, ended),
            (1, Some(Err(SourceError::CredentialsRefused)))
        );
    });
}

/// The status is in the header; the body it announces never comes.
#[test]
fn a_refusal_whose_body_is_cut_off_is_still_a_refusal() {
    paused(async {
        let mut r = rig();
        let (logins, ended) = logins_within(&mut r, 3_600, |mut c| async move {
            let (login, _) = c.until_login().await;
            c.send(&long(1, 401, login.channel, login.tag, 90).to_bytes())
                .await;
        })
        .await;
        assert_eq!(
            (logins, ended),
            (1, Some(Err(SourceError::CredentialsRefused)))
        );
    });
}

/// A non-200 message 1 after the login, with a number that is not the login's, then a close.
#[test]
fn a_refusal_that_does_not_echo_the_number_is_not_retried_for_ever() {
    paused(async {
        let mut r = rig();
        let (logins, ended) = logins_within(&mut r, 3_600, |mut c| async move {
            let (login, _) = c.until_login().await;
            c.send(&long(1, 401, login.channel, Tag::default(), 0).to_bytes())
                .await;
        })
        .await;
        assert_eq!(
            (logins, ended),
            (1, Some(Err(SourceError::CredentialsRefused)))
        );
    });
}

// ---- a refusal the camera only hints at: measured, see the report ----

#[test]
fn logins_per_hour_when_the_camera_never_confirms_one() {
    paused(async {
        let mut r = rig();
        let (closing, ended) = logins_within(&mut r, 3_600, |mut c| async move {
            c.until_login().await;
        })
        .await;
        assert_eq!(ended, None);
        let mut r = rig();
        let (silent, ended) = logins_within(&mut r, 3_600, |mut c| async move {
            c.until_login().await;
            c.closed().await;
        })
        .await;
        assert_eq!(ended, None);
        // Three quick ones, then one every 15 minutes (`lockout` checks the times over a day).
        assert_eq!((closing, silent), (6, 6));
    });
}

// ---- cancelled `next` ----

/// The camera has refused; the caller gives up on that `next` before the reply is read.
#[test]
fn a_cancelled_next_does_not_repeat_a_refused_login_at_once() {
    paused(async {
        let mut r = rig();
        let mut logins = 0;
        for _ in 0..10 {
            let level = r.level;
            let (src, cameras) = r.parts();
            // Biased: once the 401 is written, `next` is dropped without another poll.
            tokio::select! {
                biased;
                () = async {
                    let mut c = Camera::over(cameras.recv().await.expect("a connection"), level);
                    let (login, _) = c.until_login().await;
                    logins += 1;
                    c.reply(login, 401).await;
                } => {}
                ended = src.next() => {
                    assert_eq!(ended, Err(SourceError::CredentialsRefused));
                    break;
                }
                // A source that waits before the next login passes.
                () = tokio::time::sleep(Duration::from_secs(1)) => break,
            }
        }
        assert_eq!(logins, 1, "refused logins in {} ms", r.time.ms());
    });
}

/// Waiting for a retry and for a push may be cancelled: nothing is lost or repeated.
#[test]
fn cancelling_a_quiet_next_loses_no_push_and_skips_no_backoff() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let push = camera.push(&[(0, "MD", "none")]);
        for byte in push {
            camera.send(&[byte]).await;
            if let Ok(item) = tokio::time::timeout(Duration::from_millis(1), r.src.next()).await {
                assert!(matches!(item, Ok(SourceItem::Signal(_))));
            }
        }
        drop(camera);
        assert!(matches!(r.item().await, SourceItem::Lost { .. }));
        let down = r.time.ms();
        for _ in 0..19 {
            let quiet = tokio::time::timeout(Duration::from_millis(100), r.src.next()).await;
            assert!(quiet.is_err());
        }
        assert_eq!(r.dials(), 1, "{}", r.time.ms() - down);
        r.connect().await;
        assert_eq!(r.time.ms() - down, 2_000);
    });
}

// ---- stops ----

/// Answers keep-alives for `pings` rounds, then pushes `MD`, and returns what `next` yielded.
async fn quiet_then_motion(r: &mut Rig, camera: &mut Camera, pings: usize) -> SourceItem {
    let (item, ()) = tokio::join!(r.src.next(), async {
        for _ in 0..pings {
            let Some((ping, _)) = camera.try_read().await else {
                return;
            };
            camera.reply(ping, 200).await;
        }
        // The next activity: a camera pushes transitions only, so this is a new event.
        camera.motion(true).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        camera.motion(false).await;
    });
    item.expect("an item")
}

/// The stop is over the rate. The engine must learn that a stop may be missing: a stop, or `Lost`,
/// before the next activity.
#[test]
fn a_stop_lost_to_the_rate_cap_does_not_leave_motion_open() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        advance(1_000).await;
        let mut burst = long(145, 200, 0, Tag::default(), 0).to_bytes().repeat(64);
        burst.extend(camera.push(&[(0, "none", "none")]));
        camera.send(&burst).await;
        let begun = r.time.ms();
        let item = quiet_then_motion(&mut r, &mut camera, 60).await;
        assert_eq!(r.src.counters().dropped_frames, 1);
        let waited = r.time.ms() - begun;
        assert!(
            waited < 60_000,
            "motion stayed open for {waited} ms, then {item:?}"
        );
    });
}

/// No flood: the idle push after connecting and 32 ordinary activities (65 pushes, ten seconds
/// apart) while the caller was stalled. They are read in one second, and the last one is a stop.
#[test]
fn a_stalled_caller_does_not_lose_the_last_stop() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(false).await;
        for _ in 0..32 {
            for on in [true, false] {
                advance(10_000).await;
                camera.motion(on).await;
            }
        }
        let mut last = None;
        while let Ok(item) = tokio::time::timeout(Duration::from_secs(5), r.src.next()).await {
            match item.expect("an item") {
                SourceItem::Signal(s) => last = Some(s.state),
                SourceItem::Lost { .. } => {
                    last = None;
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        assert_ne!(
            last,
            Some(SignalState::Active),
            "{} dropped",
            r.src.counters().dropped_frames
        );
    });
}

/// The wall clock was wrong for the stop only. The next activity must not vanish.
#[test]
fn a_stop_without_a_wall_time_does_not_hide_the_next_start() {
    use std::sync::atomic::Ordering;
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        r.time.wall_base.store(0, Ordering::SeqCst);
        camera.motion(false).await;
        let quiet = tokio::time::timeout(Duration::from_millis(10), r.src.next()).await;
        assert!(quiet.is_err());
        r.time.wall_base.store(crate::rig::WALL0, Ordering::SeqCst);
        camera.motion(true).await;
        let next = tokio::time::timeout(Duration::from_secs(5), r.src.next()).await;
        assert!(next.is_ok(), "the start was swallowed");
    });
}

/// `MD` past the token limit was dropped, so the push does not say "no motion".
#[test]
fn a_dropped_token_is_not_reported_as_a_stop() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        let many: Vec<String> = (0..16).map(|n| format!("k{n}")).collect();
        let push = camera.push(&[(0, &format!("{},MD", many.join(",")), "none")]);
        camera.send(&push).await;
        let next = tokio::time::timeout(Duration::from_secs(5), r.src.next()).await;
        assert_eq!(r.src.counters().dropped_tokens, 1);
        assert_ne!(next, Ok(Ok(motion(false, r.now()))), "an invented stop");
    });
}

/// The event of our channel has no usable status: like a malformed push it may have been the stop.
#[test]
fn an_unreadable_event_of_the_channel_is_not_ignored_while_motion_is_open() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        let body = xml(
            "<AlarmEventList><AlarmEvent><channelId>0</channelId></AlarmEvent></AlarmEventList>",
        );
        let push = camera.frame(long(33, 200, 0, Tag::default(), body.len()), &body);
        camera.send(&push).await;
        let next = tokio::time::timeout(Duration::from_secs(5), r.src.next()).await;
        assert_eq!(r.src.counters().skipped_events, 1);
        assert!(next.is_ok(), "nothing was reported");
    });
}

// ---- hostile peers ----

/// Whole frames that are not the reply, one a second, do not extend a handshake deadline.
#[test]
fn a_peer_that_chats_instead_of_answering_gets_ten_seconds() {
    paused(async {
        let mut r = rig();
        let both = r.with_camera(|mut c| async move {
            use tokio::io::AsyncWriteExt as _;
            c.until_login().await;
            loop {
                let noise = long(145, 200, 0, Tag::default(), 0).to_bytes();
                if c.wire.write_all(&noise).await.is_err() {
                    std::future::pending::<()>().await;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        let _ = tokio::time::timeout(Duration::from_millis(10_001), both).await;
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Timeout(Step::LoginReply))
        );
    });
}

/// A second nonce reply with another level changes nothing: the level is fixed by the first.
#[test]
fn a_second_nonce_reply_does_not_change_the_level_or_repeat_the_login() {
    paused(async {
        let mut r = rig();
        let (item, mut camera) = r
            .with_camera(|mut c| async move {
                let nonce = c.read(1).await;
                let first = c.nonce_frame(nonce, crate::rig::NONCE);
                c.level = 0x00;
                let second = c.nonce_frame(nonce, "OTHERNONCE");
                c.send(&[first, second].concat()).await;
                let login = c.read(1).await;
                c.reply(login, 200).await;
                let subscribe = c.read(31).await;
                c.reply(subscribe, 200).await;
                c
            })
            .await;
        assert!(matches!(item, Ok(SourceItem::Connected { .. })));
        assert_eq!(r.src.encryption().expect("level").received, 0x12);
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        assert_eq!(r.src.counters().unexpected_messages, 1);
    });
}
