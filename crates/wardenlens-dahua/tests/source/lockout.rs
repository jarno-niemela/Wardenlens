//! How often a credential may be sent, and which answers end the source (ADR 0012 5.2 and 5.4,
//! amended by #318). The camera's own lock-out counter is the risk, so every bound is exact.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns"
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wardenlens_core::connection::{ConnectionState, FailureKind};
use wardenlens_core::events::{SignalSource as _, SourceError, SourceItem};
use wardenlens_core::time::MonoMs;
use wardenlens_dahua::{SessionError, Step};

use crate::rig::{
    Camera, NONCE, OK, Rig, Time, advance, challenge, event, paused, rig, run, status, unauthorized,
};

const DAY: u64 = 86_400;

fn stale(nonce: &str) -> String {
    challenge(nonce) + ", stale=true"
}

/// After a refusal ten ticks with the same credential open no connection and ask nobody; a new
/// source, which is what a changed credential gets (#784), tries once.
#[test]
fn a_401_or_403_to_the_credential_is_final() {
    paused(async {
        for code in [401, 403] {
            for with_challenge in [false, true] {
                let mut r = rig();
                let (item, ()) = r
                    .with_camera(|mut c| async move {
                        c.until_login().await;
                        let mut answer = status(code);
                        if with_challenge {
                            // A camera that repeats its nonce refuses too, whatever it calls it.
                            answer =
                                unauthorized(&[&stale(NONCE)]).replace("401", &code.to_string());
                        }
                        c.send(&answer).await;
                    })
                    .await;
                assert_eq!(item, Err(SourceError::CredentialsRefused), "{code}");
                assert_eq!(r.src.last_error(), Some(&SessionError::LoginRefused(code)));
                for _ in 0..10 {
                    advance(60_000).await;
                    assert_eq!(r.src.next().await, Err(SourceError::CredentialsRefused));
                }
                assert_eq!((r.requests(), r.dials()), (1, 1));
                let ConnectionState::Degraded {
                    last_error_kind,
                    next_retry,
                    ..
                } = r.src.state()
                else {
                    panic!("{:?}", r.src.state())
                };
                assert_eq!(last_error_kind, FailureKind::Auth);
                assert_eq!(next_retry, MonoMs::from_millis(u64::MAX));
            }
        }
        let mut changed = rig();
        changed.connect().await;
        assert_eq!(changed.dials(), 1);
    });
}

/// `stale=true` with a new nonce is answered once; whatever comes next but a 200 is judged like
/// any answer to the credential.
#[test]
fn a_stale_nonce_is_answered_once() {
    paused(async {
        for (last, want) in [
            (OK.to_owned(), None),
            (unauthorized(&[&stale("n3")]), Some(401)),
            (status(403), Some(403)),
        ] {
            let mut r = rig();
            let (item, ()) = r
                .with_camera(|mut c| async move {
                    c.until_login().await;
                    c.send(&unauthorized(&[&stale("n2")])).await;
                    c.read_digest("n2").await;
                    c.send(&last).await;
                })
                .await;
            match want {
                None => assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}"),
                Some(code) => {
                    assert_eq!(item, Err(SourceError::CredentialsRefused));
                    assert_eq!(r.src.last_error(), Some(&SessionError::LoginRefused(code)));
                }
            }
            assert_eq!(r.dials(), 1);
        }
    });
}

/// Without `stale=true` a new nonce is no second chance, and neither is a stale Basic or a stale
/// 403.
#[test]
fn a_new_challenge_that_is_not_stale_is_a_refusal() {
    paused(async {
        for answer in [
            unauthorized(&[&challenge("n2")]),
            unauthorized(&["Basic realm=\"x\", stale=true"]),
            unauthorized(&[&stale("n2")]).replace("401", "403"),
        ] {
            let mut r = rig();
            let (item, ()) = r
                .with_camera(|mut c| async move {
                    c.until_login().await;
                    c.send(&answer).await;
                })
                .await;
            assert_eq!(item, Err(SourceError::CredentialsRefused));
        }
    });
}

#[derive(Debug, Clone, Copy)]
enum How {
    Close,
    Silence,
    Status(u16),
    Junk,
}

/// Treats one login with `how` and writes down when it came.
async fn no_verdict(how: How, mut c: Camera, sent: Arc<Mutex<Vec<u64>>>, time: Time) {
    if !c.login_or_close().await {
        return;
    }
    sent.lock().unwrap().push(time.ms());
    match how {
        How::Close => {}
        How::Silence => c.closed().await,
        How::Status(code) => c.send(&status(code)).await,
        How::Junk => c.send("no HTTP at all\r\n\r\n").await,
    }
}

/// A login that got no answer is retried once; from the second in a row on they are 15 minutes
/// apart, for ever.
#[test]
fn logins_without_a_clear_answer_are_slowed_down() {
    paused(async {
        for how in [How::Close, How::Silence, How::Status(500), How::Junk] {
            let mut r = rig();
            let sent = Arc::new(Mutex::new(Vec::new()));
            let time = r.time.clone();
            let (_, ended) = run(&mut r, DAY, |c| {
                no_verdict(how, c, sent.clone(), time.clone())
            })
            .await;
            assert_eq!(ended, None, "{how:?}");
            let sent = sent.lock().unwrap().clone();
            assert!(sent[1] < 60_000, "{how:?} {sent:?}");
            let gaps: Vec<u64> = sent.windows(2).skip(1).map(|w| w[1] - w[0]).collect();
            assert!(gaps.iter().all(|g| *g == 900_000), "{how:?} {gaps:?}");
            assert_eq!(sent.len(), 97, "{how:?}");
            assert_eq!(r.src.unconfirmed_logins(), 97);
            assert_eq!(r.src.counters().slowed_logins, 96);
            let last = r.src.login_hold().unwrap().as_millis();
            assert_eq!(last, sent[96] + 900_000);
        }
    });
}

/// Runs the source against a camera that calls the nonce of its `n`th login stale (with a new
/// nonce) where `stales(n)`, and closes otherwise. Returns when each login came.
async fn logins_when_stale(r: &mut Rig, secs: u64, stales: impl Fn(usize) -> bool) -> Vec<u64> {
    let sent = Mutex::new(Vec::new());
    let time = r.time.clone();
    run(r, secs, |mut c| {
        let (sent, time, stales) = (&sent, &time, &stales);
        async move {
            while let Some(request) = c.try_read().await {
                let answer = if request.header("authorization").is_none() {
                    unauthorized(&[&challenge(NONCE)])
                } else {
                    let n = sent.lock().unwrap().len();
                    sent.lock().unwrap().push(time.ms());
                    if !stales(n) {
                        return;
                    }
                    unauthorized(&[&stale(&format!("s{n}"))])
                };
                c.send(&answer).await;
            }
        }
    })
    .await;
    sent.into_inner().unwrap()
}

/// The camera may count each answer to a stale nonce as a login, so the source does too: the
/// second one of the first attempt is the last quick one, and later attempts send one each.
#[test]
fn every_credential_of_an_attempt_counts() {
    paused(async {
        let mut r = rig();
        let sent = logins_when_stale(&mut r, 3_000, |n| n != 1).await;
        assert_eq!(sent, [0, 0, 900_000, 1_800_000, 2_700_000]);
        assert_eq!(r.src.unconfirmed_logins(), 5);
        assert_eq!(r.src.counters().slowed_logins, 4);
        // Not a refusal: the camera called the nonce old, not the password wrong.
        assert_eq!(r.src.last_error(), Some(&SessionError::StaleNonce));
        assert_eq!(r.src.login_hold(), Some(MonoMs::from_millis(3_600_000)));
    });
}

/// Every order of lost logins and stale nonces: never a third credential within 15 minutes, the
/// lock-out threshold of note 10.5.
#[test]
fn no_order_of_lost_and_stale_logins_sends_a_third_credential_early() {
    paused(async {
        for order in 0_u32..32 {
            let mut r = rig();
            let sent = logins_when_stale(&mut r, 7_200, |n| order >> (n % 5) & 1 == 1).await;
            assert!(sent.len() >= 2, "{order:05b} {sent:?}");
            let slow = sent.windows(2).skip(1).all(|w| w[1] - w[0] >= 900_000);
            assert!(slow, "{order:05b} {sent:?}");
            // Two stale answers in one attempt are a refusal; nothing else ends the source.
            let refused = order & 3 == 3;
            assert_eq!(sent.len() == 2, refused, "{order:05b} {sent:?}");
        }
    });
}

/// After the wait a login that is accepted starts the count over, a stale nonce included.
#[test]
fn a_held_back_answer_is_followed_by_a_normal_attempt() {
    paused(async {
        let mut r = rig();
        let sent = logins_when_stale(&mut r, 60, |n| n == 1).await;
        assert_eq!(sent, [0, 2_000]);
        assert_eq!(r.src.last_error(), Some(&SessionError::StaleNonce));
        // Its first login broke the connection, so the answer comes on a new one.
        let (src, cameras) = r.parts();
        let (item, ()) = tokio::join!(src.next(), async {
            let mut c = Camera::new(cameras.recv().await.expect("a retry"));
            assert!(!c.login_or_close().await);
            let mut c = Camera::new(cameras.recv().await.expect("a new connection"));
            assert!(c.login_or_close().await);
            c.send(OK).await;
        });
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert_eq!((r.time.ms(), r.src.unconfirmed_logins()), (902_000, 0));
    });
}

#[test]
fn only_a_200_to_the_credential_ends_the_slow_phase() {
    paused(async {
        let mut r = rig();
        run(&mut r, 60, |mut c| async move {
            c.login_or_close().await;
        })
        .await;
        assert_eq!(r.src.unconfirmed_logins(), 2);
        // The next attempt fails before the login: neither counted nor forgotten.
        run(&mut r, 900, |mut c| async move {
            c.read_plain().await;
        })
        .await;
        assert_eq!(r.src.last_error(), Some(&SessionError::PeerClosed));
        assert_eq!(r.src.unconfirmed_logins(), 2);
        assert_eq!(r.src.counters().slowed_logins, 1);
        let (src, cameras) = r.parts();
        let (item, ()) = tokio::join!(src.next(), async {
            loop {
                let mut c = Camera::new(cameras.recv().await.expect("a connection"));
                if c.login_or_close().await {
                    return c.send(OK).await;
                }
            }
        });
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert_eq!((r.src.unconfirmed_logins(), r.src.login_hold()), (0, None));
    });
}

/// A caller that drops `next` in the middle of a login has sent it: it counts, and the next
/// attempt waits.
#[test]
fn a_cancelled_login_counts() {
    paused(async {
        let mut r = rig();
        for n in 1..=2_u32 {
            let both = r.with_camera(|mut c| async move {
                c.until_login().await;
                std::future::pending::<()>().await;
            });
            assert!(
                tokio::time::timeout(Duration::from_secs(5), both)
                    .await
                    .is_err()
            );
            assert_eq!(r.src.unconfirmed_logins(), n);
        }
        let before = r.requests();
        assert!(
            tokio::time::timeout(Duration::from_secs(890), r.src.next())
                .await
                .is_err()
        );
        assert_eq!(r.requests(), before);
        assert_eq!(r.src.last_error(), Some(&SessionError::Abandoned));
    });
}

/// How many logins a camera sees in the first hour when it accepts every one and drops the
/// stream after `up` seconds, with or without an event in it.
async fn logins_in_the_first_hour(r: &mut Rig, up: u64, with_event: bool) -> Vec<u64> {
    let logins = Arc::new(AtomicUsize::new(0));
    let (at, ended) = run(r, 3_600, |mut c| {
        let logins = logins.clone();
        async move {
            c.accept().await;
            logins.fetch_add(1, Ordering::SeqCst);
            if with_event {
                c.send(&event("Start", 0)).await;
            }
            tokio::time::sleep(Duration::from_secs(up)).await;
        }
    })
    .await;
    assert_eq!(ended, None);
    assert_eq!(at.len(), logins.load(Ordering::SeqCst));
    at
}

/// The backoff does not start over on the 200, nor on a first part: it takes 30 s of stream.
#[test]
fn a_camera_that_accepts_and_then_closes_is_not_logged_in_to_in_a_loop() {
    paused(async {
        for with_event in [false, true] {
            let mut r = rig();
            let at = logins_in_the_first_hour(&mut r, 0, with_event).await;
            assert_eq!(at[..6], [0, 2_000, 5_000, 11_000, 23_000, 45_500]);
            assert_eq!(at.len(), 163, "one login per 22.5 s, the capped delay");
            assert_eq!(r.src.unconfirmed_logins(), 0);
        }
        // Up for 29 s is not stable yet, up for 30 s is.
        let gaps = |at: &[u64]| [at[1] - at[0], at[2] - at[1], at[3] - at[2]];
        let at = logins_in_the_first_hour(&mut rig(), 29, true).await;
        assert_eq!(gaps(&at), [31_000, 32_000, 35_000]);
        let at = logins_in_the_first_hour(&mut rig(), 30, true).await;
        assert_eq!(gaps(&at), [32_000; 3]);
    });
}

#[test]
fn a_login_that_times_out_is_reported_as_such() {
    paused(async {
        let mut r = rig();
        let (at, _) = run(&mut r, 13, |mut c| async move {
            c.login_or_close().await;
            c.closed().await;
        })
        .await;
        // The third connection carries the second login (see `login`).
        assert_eq!(at, [0, 12_000, 12_000]);
        let want = SessionError::Timeout(Step::ResponseHead);
        assert_eq!(r.src.last_error(), Some(&want));
    });
}

/// Junk in answer to the second request of a connection may be a camera that cannot take one:
/// the next login gets a connection of its own, as after a close or a timeout.
#[test]
fn a_malformed_answer_to_a_second_request_stops_the_reuse() {
    paused(async {
        let mut r = rig();
        let (at, _) = run(&mut r, 3, |mut c| async move {
            if c.login_or_close().await {
                c.send("no HTTP at all\r\n\r\n").await;
            }
        })
        .await;
        assert_eq!(at, [0, 2_000, 2_000]);
        assert_eq!(r.src.last_error(), Some(&SessionError::BadResponse));
    });
}
