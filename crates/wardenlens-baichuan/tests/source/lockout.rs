//! How often a login may be sent, and which replies end the source (ADR 0012 5.1 as amended by
//! #317). The camera's own lock-out counter is the risk, so every bound here is exact.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns"
)]

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use wardenlens_baichuan::{
    HeaderError, MAX_BODY_PRE_LOGIN, SessionError, Step, Tag, UNCONFIRMED_LOGIN_WAIT, Variant,
};
use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{SignalSource as _, SourceError};
use wardenlens_core::time::MonoMs;

use crate::rig::{Camera, NONCE, Request, Rig, advance, long, motion, paused, rig};

const DAY: u64 = 86_400;

/// Runs the source for `secs` against a camera that treats every connection with `script`.
/// Returns when each connection was made (the handshake takes no time, so also when each login
/// was sent) and the error that ended the source, if one did. Items are read and dropped.
async fn run<F: Future<Output = ()>>(
    r: &mut Rig,
    secs: u64,
    script: impl Fn(Camera) -> F,
) -> (Vec<u64>, Option<SourceError>) {
    let (level, time) = (r.level, r.time.clone());
    let (src, cameras) = r.parts();
    let mut at = Vec::new();
    let ended = {
        let camera = async {
            loop {
                let wire = cameras.recv().await.expect("a connection");
                at.push(time.ms());
                script(Camera::over(wire, level)).await;
            }
        };
        let source = async {
            loop {
                if let Err(e) = src.next().await {
                    return e;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(secs), async {
            tokio::select! {
                e = source => e,
                () = camera => unreachable!(),
            }
        })
        .await
        .ok()
    };
    (at, ended)
}

// ---- replies that end the source ----

/// What the camera sends after the login.
type Reply = fn(&Camera, Request) -> Vec<u8>;

fn with_offset(login: Request, status: u16) -> Vec<u8> {
    let mut header = long(1, status, login.channel, login.tag, 4);
    if let Variant::Long { payload_offset, .. } = &mut header.variant {
        *payload_offset = 5;
    }
    header.to_bytes()
}

fn short_echo(c: &Camera, login: Request, class: [u8; 2]) -> Vec<u8> {
    let mut reply = c.nonce_frame(login, NONCE);
    reply[18..20].copy_from_slice(&class);
    reply
}

fn over_the_cap() -> usize {
    usize::try_from(MAX_BODY_PRE_LOGIN).expect("length") + 1
}

/// Every echoed reply but a 24-byte header with status 200 is final, from the header alone: the
/// camera then keeps the connection open and sends nothing more.
#[test]
fn an_echoed_reply_other_than_a_long_200_is_final_as_soon_as_its_header_is_there() {
    const REFUSED: Option<u16> = Some(401);
    let table: [(&str, Reply, Option<u16>); 8] = [
        (
            "whole",
            |_, l| long(1, 401, l.channel, l.tag, 0).to_bytes(),
            REFUSED,
        ),
        (
            "body missing",
            |_, l| long(1, 401, l.channel, l.tag, 90).to_bytes(),
            REFUSED,
        ),
        (
            "last four header bytes missing",
            |_, l| long(1, 401, l.channel, l.tag, 0).to_bytes()[..20].to_vec(),
            REFUSED,
        ),
        (
            "body over the cap",
            |_, l| long(1, 401, l.channel, l.tag, over_the_cap()).to_bytes(),
            REFUSED,
        ),
        (
            "payload offset beyond the body",
            |_, l| with_offset(l, 401),
            REFUSED,
        ),
        (
            "short header, class of the nonce reply",
            |c, l| short_echo(c, l, [0x14, 0x66]),
            None,
        ),
        (
            "short header, class of a request",
            |c, l| short_echo(c, l, [0x14, 0x65]),
            None,
        ),
        (
            "a class of neither form",
            |c, l| short_echo(c, l, [0x14, 0x67]),
            None,
        ),
    ];
    paused(async move {
        for (name, reply, status) in table {
            let mut r = rig();
            let (logins, ended) = run(&mut r, DAY, |mut c| async move {
                let (login, _) = c.until_login().await;
                let bytes = reply(&c, login);
                c.send(&bytes).await;
                c.closed().await;
            })
            .await;
            assert_eq!(
                (logins, ended),
                (vec![0], Some(SourceError::CredentialsRefused)),
                "{name}"
            );
            assert_eq!(r.time.ms(), 0, "{name}");
            let want = status.map_or(SessionError::LoginNotAccepted, SessionError::LoginRefused);
            assert_eq!(r.src.last_error(), Some(&want), "{name}");
        }
    });
}

/// A 401 that does not echo the request is held until the attempt ends without a 200, however it
/// ends.
#[test]
fn a_refusal_that_does_not_echo_is_final_however_the_attempt_ends() {
    let strays: [(&str, Reply); 4] = [
        ("number", |_, l| {
            long(1, 401, l.channel, Tag([9, 9, 9]), 0).to_bytes()
        }),
        ("channel", |_, l| long(1, 401, 250, l.tag, 0).to_bytes()),
        ("both", |_, _| {
            long(1, 401, 250, Tag([9, 9, 9]), 0).to_bytes()
        }),
        ("its body is missing", |_, l| {
            long(1, 401, 250, l.tag, 90).to_bytes()
        }),
    ];
    paused(async move {
        for (name, stray) in strays {
            for (ending, wait) in [("close", 0), ("silence", 10_000), ("bad magic", 0)] {
                let mut r = rig();
                let (logins, ended) = run(&mut r, DAY, |mut c| async move {
                    let (login, _) = c.until_login().await;
                    let mut bytes = stray(&c, login);
                    if ending == "bad magic" {
                        bytes.resize(24 + 90 * usize::from(name == "its body is missing"), 0);
                        bytes.extend([0xff; 4]);
                    }
                    c.send(&bytes).await;
                    if ending != "close" {
                        c.closed().await;
                    }
                })
                .await;
                assert_eq!(
                    (logins, ended, r.time.ms()),
                    (vec![0], Some(SourceError::CredentialsRefused), wait),
                    "{name}, {ending}"
                );
                assert_eq!(r.src.last_error(), Some(&SessionError::LoginRefused(401)));
            }
        }
    });
}

/// The first status is the one reported, and a stray 200 or short form is no refusal.
#[test]
fn only_a_non_200_status_is_held_as_a_refusal() {
    paused(async {
        for (first, second, want) in [
            (Some(400), Some(401), Some(SourceError::CredentialsRefused)),
            (Some(200), None, None),
            (None, None, None),
        ] {
            let mut r = rig();
            let (_, ended) = run(&mut r, 60, |mut c| async move {
                let (login, _) = c.until_login().await;
                let stray = Request {
                    tag: Tag([9, 9, 9]),
                    ..login
                };
                for status in [first, second].into_iter().flatten() {
                    c.reply(stray, status).await;
                }
                if first.is_none() {
                    let short = c.nonce_frame(stray, NONCE);
                    c.send(&short).await;
                }
            })
            .await;
            assert_eq!(ended, want, "{first:?}");
            let error = match want {
                Some(_) => SessionError::LoginRefused(400),
                None => SessionError::PeerClosed,
            };
            assert_eq!(r.src.last_error(), Some(&error));
        }
    });
}

/// The 200 wins for good: a subscription that fails after it does not revive the stray refusal.
#[test]
fn a_stray_refusal_is_forgotten_once_the_login_is_accepted() {
    paused(async {
        let mut r = rig();
        let (logins, ended) = run(&mut r, 3, |mut c| async move {
            let (login, _) = c.until_login().await;
            c.send(&long(1, 401, 250, login.tag, 0).to_bytes()).await;
            c.reply(login, 200).await;
            c.read(31).await;
        })
        .await;
        assert_eq!((logins, ended), (vec![0, 2_000], None));
        assert_eq!(r.src.last_error(), Some(&SessionError::PeerClosed));
    });
}

/// An echoed answer is what the camera said about this login, so its status is the one reported.
#[test]
fn an_echoed_refusal_is_reported_rather_than_a_stray_one() {
    paused(async {
        for (short, want) in [
            (false, SessionError::LoginRefused(400)),
            (true, SessionError::LoginNotAccepted),
        ] {
            let mut r = rig();
            let (item, ()) = r
                .with_camera(|mut c| async move {
                    let (login, _) = c.until_login().await;
                    c.send(&long(1, 401, 250, login.tag, 0).to_bytes()).await;
                    if short {
                        let reply = c.nonce_frame(login, NONCE);
                        c.send(&reply).await;
                    } else {
                        c.reply(login, 400).await;
                    }
                })
                .await;
            assert_eq!(item, Err(SourceError::CredentialsRefused));
            assert_eq!(r.src.last_error(), Some(&want));
        }
    });
}

/// Reads the first 20 bytes of the login, answers, and hangs up or stops reading.
async fn answer_early(mut c: Camera, reply: Reply, hangs_up: bool) {
    let nonce = c.read(1).await;
    let bytes = c.nonce_frame(nonce, NONCE);
    c.send(&bytes).await;
    let mut head = [0_u8; 20];
    tokio::io::AsyncReadExt::read_exact(&mut c.wire, &mut head)
        .await
        .expect("the start of the login");
    let login = Request {
        id: 1,
        channel: head[12],
        tag: Tag([head[13], head[14], head[15]]),
    };
    let bytes = reply(&c, login);
    c.send(&bytes).await;
    if !hangs_up {
        std::future::pending::<()>().await;
    }
}

/// The camera reads only the start of the login and answers. The write fails, at once when the
/// camera hangs up and after 10 s when it does not, and what has arrived by then is judged.
#[test]
fn an_answer_to_a_half_written_login_is_judged() {
    const REFUSED: Option<SessionError> = Some(SessionError::LoginRefused(401));
    // The answer, the refusal it is (else the write's own error stays), and the logins that are
    // unconfirmed afterwards.
    let table: [(&str, Reply, Option<SessionError>, u32); 7] = [
        (
            "refused",
            |_, l| long(1, 401, l.channel, l.tag, 0).to_bytes(),
            REFUSED,
            1,
        ),
        (
            "refused behind another frame",
            |_, l| {
                let noise = long(145, 200, 0, Tag::default(), 0).to_bytes();
                [noise, long(1, 401, l.channel, l.tag, 0).to_bytes()].concat()
            },
            REFUSED,
            1,
        ),
        (
            "refused without an echo",
            |_, l| long(1, 401, 250, l.tag, 0).to_bytes(),
            REFUSED,
            1,
        ),
        (
            "no status",
            |c, l| short_echo(c, l, [0x14, 0x66])[..20].to_vec(),
            Some(SessionError::LoginNotAccepted),
            1,
        ),
        (
            "accepted",
            |_, l| long(1, 200, l.channel, l.tag, 0).to_bytes(),
            None,
            0,
        ),
        ("bad magic", |_, _| vec![0xff; 24], None, 1),
        ("nothing", |_, _| Vec::new(), None, 1),
    ];
    paused(async move {
        for (name, reply, refusal, unconfirmed) in table {
            for hangs_up in [true, false] {
                let mut r = rig();
                r.net.pipe.store(100, Ordering::SeqCst);
                let (logins, ended) = run(&mut r, 11, |c| answer_early(c, reply, hangs_up)).await;
                let case = format!("{name}, hangs up: {hangs_up}");
                let error = r.src.last_error().unwrap();
                if let Some(refusal) = &refusal {
                    assert_eq!(ended, Some(SourceError::CredentialsRefused), "{case}");
                    assert_eq!((logins, error), (vec![0], refusal), "{case}");
                    assert_eq!(r.time.ms(), if hangs_up { 0 } else { 10_000 }, "{case}");
                    assert_eq!(r.src.unconfirmed_logins(), unconfirmed, "{case}");
                    continue;
                }
                assert_eq!(ended, None, "{case}");
                if hangs_up {
                    assert!(matches!(error, SessionError::Io(_)), "{case}: {error}");
                    continue;
                }
                assert_eq!(error, &SessionError::Timeout(Step::Write), "{case}");
                assert_eq!(r.src.unconfirmed_logins(), unconfirmed, "{case}");
                // The one read after the failed write waits a moment and no longer.
                let failed_at = if name == "nothing" { 10_100 } else { 10_000 };
                assert!(
                    matches!(r.src.state(), ConnectionState::Backoff { until, .. }
                        if until.as_millis() == failed_at + 2_000),
                    "{case}: {:?}",
                    r.src.state()
                );
            }
        }
    });
}

/// The header of the camera's own 200 clears a stray status, but only the whole 200 confirms.
#[test]
fn an_echoed_200_without_its_body_clears_a_stray_refusal_and_stays_unconfirmed() {
    paused(async {
        for len in [90, over_the_cap()] {
            let mut r = rig();
            let (logins, ended) = run(&mut r, 3, |mut c| async move {
                let (login, _) = c.until_login().await;
                c.send(&long(1, 401, 250, login.tag, 0).to_bytes()).await;
                c.send(&long(1, 200, login.channel, login.tag, len).to_bytes())
                    .await;
            })
            .await;
            assert_eq!((logins, ended), (vec![0, 2_000], None), "{len}");
            assert_eq!(r.src.unconfirmed_logins(), 2, "{len}");
            let error = r.src.last_error();
            assert!(matches!(error, Some(SessionError::Header(_))), "{error:?}");
        }
    });
}

/// Without the magic it is no frame, whatever the other bytes say: the login is unconfirmed.
#[test]
fn a_refusal_with_a_bad_magic_is_no_refusal() {
    paused(async {
        let mut r = rig();
        let (_, ended) = run(&mut r, 1, |mut c| async move {
            let (login, _) = c.until_login().await;
            let mut bytes = long(1, 401, login.channel, login.tag, 0).to_bytes();
            bytes[3] ^= 1;
            c.send(&bytes).await;
        })
        .await;
        assert_eq!(ended, None);
        let bad_magic = SessionError::Header(HeaderError::BadMagic);
        assert_eq!(r.src.last_error(), Some(&bad_magic));
        assert_eq!(r.src.unconfirmed_logins(), 1);
    });
}

/// A refusal after the slow phase began is a refusal, not one more unanswered login.
#[test]
fn a_refusal_after_unconfirmed_logins_ends_the_source() {
    paused(async {
        let mut r = rig();
        run(&mut r, 6, |c| no_verdict(How::Close, c)).await;
        assert_eq!(r.src.counters().slowed_logins, 1);
        let (logins, ended) = run(&mut r, DAY, |mut c| async move {
            let (login, _) = c.until_login().await;
            c.reply(login, 401).await;
        })
        .await;
        let want = (vec![905_000], Some(SourceError::CredentialsRefused));
        assert_eq!((logins, ended), want);
        assert_eq!(r.src.counters().slowed_logins, 1);
    });
}

/// Before the login is written nothing here can be about the credential.
#[test]
fn a_401_before_the_login_is_not_held_against_it() {
    paused(async {
        let mut r = rig();
        let (logins, ended) = run(&mut r, 1, |mut c| async move {
            let nonce = c.read(1).await;
            c.send(&long(1, 401, 250, nonce.tag, 0).to_bytes()).await;
        })
        .await;
        assert_eq!((logins, ended), (vec![0], None));
        assert_eq!(r.src.last_error(), Some(&SessionError::PeerClosed));
        assert_eq!(r.src.unconfirmed_logins(), 0);
    });
}

// ---- logins nobody answers ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Close,
    Silent,
    CutOff200,
    BadMagic,
    ResetWrite,
}

async fn no_verdict(how: How, mut c: Camera) {
    if how == How::ResetWrite {
        // The pipe takes 20 bytes, so the login is written in part when the camera goes away.
        let nonce = c.read(1).await;
        let reply = c.nonce_frame(nonce, NONCE);
        c.send(&reply).await;
        let mut some = [0_u8; 20];
        tokio::io::AsyncReadExt::read_exact(&mut c.wire, &mut some)
            .await
            .expect("part of the login");
        return;
    }
    let (login, _) = c.until_login().await;
    match how {
        How::Silent => c.closed().await,
        How::CutOff200 => {
            let header = long(1, 200, login.channel, login.tag, 90);
            c.send(&header.to_bytes()).await;
        }
        How::BadMagic => c.send(&[0xff; 24]).await,
        How::Close | How::ResetWrite => {}
    }
}

/// After the third in a row the next login is 15 minutes after the last one: in a day three
/// quick ones and 95 slow ones, whatever the camera does instead of answering.
#[test]
fn unconfirmed_logins_are_three_and_then_one_every_fifteen_minutes() {
    paused(async {
        for how in [
            How::Close,
            How::Silent,
            How::CutOff200,
            How::BadMagic,
            How::ResetWrite,
        ] {
            let mut r = rig();
            if how == How::ResetWrite {
                r.net.pipe.store(20, Ordering::SeqCst);
            }
            let (logins, ended) = run(&mut r, DAY, |c| no_verdict(how, c)).await;
            let quick = if how == How::Silent {
                [0, 12_000, 25_000]
            } else {
                [0, 2_000, 5_000]
            };
            let slow = (1..=95).map(|n| quick[2] + n * 900_000);
            let want: Vec<u64> = quick.into_iter().chain(slow).collect();
            assert_eq!(logins, want, "{how:?}");
            assert_eq!(ended, None, "{how:?}");
            assert_eq!(r.src.unconfirmed_logins(), 98, "{how:?}");
            assert_eq!(r.src.counters().slowed_logins, 96, "{how:?}");
            assert_eq!(
                r.src.login_hold(),
                Some(MonoMs::from_millis(
                    want[97] + UNCONFIRMED_LOGIN_WAIT.as_millis()
                ))
            );
            let error = r.src.last_error().unwrap();
            assert!(
                match how {
                    How::Close => error == &SessionError::PeerClosed,
                    How::Silent => error == &SessionError::Timeout(Step::LoginReply),
                    How::CutOff200 =>
                        matches!(error, SessionError::Header(HeaderError::Truncated { .. })),
                    How::BadMagic => error == &SessionError::Header(HeaderError::BadMagic),
                    How::ResetWrite => matches!(error, SessionError::Io(_)),
                },
                "{how:?}: {error}"
            );
        }
    });
}

/// Every third login is answered 200, so there are never three unconfirmed in a row and never a
/// long wait. The subscription fails each time: only the login's own answer matters.
#[test]
fn a_200_resets_the_count_even_when_the_attempt_then_fails() {
    paused(async {
        for (accepted_every, slowed) in [(3, false), (4, true)] {
            let mut r = rig();
            let connections = AtomicU64::new(0);
            let (logins, ended) = run(&mut r, 3_600, |mut c| {
                let nth = connections.fetch_add(1, Ordering::SeqCst) + 1;
                let accept = nth.is_multiple_of(accepted_every);
                async move {
                    if accept {
                        c.until_subscribe().await;
                    } else {
                        c.until_login().await;
                    }
                }
            })
            .await;
            assert_eq!(ended, None);
            let longest = logins.windows(2).map(|w| w[1] - w[0]).max().unwrap();
            if slowed {
                assert_eq!(longest, 900_000);
            } else {
                assert!(longest <= 60_000, "{longest}");
            }
            assert_eq!(r.src.counters().slowed_logins > 0, slowed);
        }
    });
}

/// Attempts that fail before the login is written neither count nor reset the count.
#[test]
fn failures_before_the_login_do_not_count() {
    paused(async {
        let nonce_then_close = |mut c: Camera| async move {
            c.read(1).await;
        };
        let mut r = rig();
        let (dials, ended) = run(&mut r, 3_600, nonce_then_close).await;
        // 2, 3, 6 and 12 s, then every 22.5 s: the ordinary backoff all along.
        assert_eq!(dials[..6], [0, 2_000, 5_000, 11_000, 23_000, 45_500]);
        assert_eq!((dials.len(), ended), (163, None));
        assert_eq!((r.src.unconfirmed_logins(), r.src.login_hold()), (0, None));

        // Two unconfirmed ones, the failures above in between, and a third: the wait begins.
        let mut r = rig();
        run(&mut r, 4, |c| no_verdict(How::Close, c)).await;
        assert_eq!(r.src.unconfirmed_logins(), 2);
        run(&mut r, 600, nonce_then_close).await;
        assert_eq!((r.src.unconfirmed_logins(), r.src.login_hold()), (2, None));
        run(&mut r, 30, |c| no_verdict(How::Close, c)).await;
        assert_eq!(r.src.unconfirmed_logins(), 3);
        let (dials, _) = run(&mut r, 860, nonce_then_close).await;
        assert_eq!(dials, []);
    });
}

/// A camera that accepts and drops at once: the backoff alone would send five in 23 s.
#[test]
fn no_minute_holds_more_than_four_logins_even_when_all_are_accepted() {
    paused(async {
        let mut r = rig();
        let (logins, ended) = run(&mut r, 3_600, |mut c| async move {
            c.accept_all().await;
        })
        .await;
        assert_eq!(ended, None);
        // The fifth waits for the first to be a minute old.
        assert_eq!(logins[..6], [0, 2_000, 5_000, 11_000, 60_000, 82_500]);
        for five in logins.windows(5) {
            assert!(five[4] - five[0] >= 60_000, "{five:?}");
        }
        assert_eq!(r.src.unconfirmed_logins(), 0);
        assert_eq!(r.src.counters().slowed_logins, 0);
    });
}

/// A connection that stays up resets the backoff, so the limit is needed again and again.
#[test]
fn the_limit_of_four_logins_a_minute_slides() {
    paused(async {
        let mut r = rig();
        let connections = AtomicU64::new(0);
        let (logins, ended) = run(&mut r, 7_200, |mut c| {
            let nth = connections.fetch_add(1, Ordering::SeqCst);
            async move {
                c.accept_all().await;
                if nth % 6 == 5 {
                    // Longer than the 30 s after which core forgets the outage.
                    let ping = c.read(93).await;
                    c.reply(ping, 200).await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        })
        .await;
        assert_eq!(ended, None);
        let held = logins.windows(5).filter(|w| w[4] - w[0] == 60_000).count();
        assert!(held > 5, "the limit was reached {held} times");
        for five in logins.windows(5) {
            assert!(five[4] - five[0] >= 60_000, "{five:?}");
        }
    });
}

// ---- cancelled attempts ----

/// Runs one connection up to a written login, then drops `next`. `false` when the source did
/// not connect within `secs`.
async fn cancel_after_login(r: &mut Rig, secs: u64, stray: Option<u16>) -> bool {
    let level = r.level;
    let (src, cameras) = r.parts();
    tokio::select! {
        biased;
        () = async {
            let mut c = Camera::over(cameras.recv().await.expect("a connection"), level);
            let (login, _) = c.until_login().await;
            if let Some(status) = stray {
                c.send(&long(1, status, 250, login.tag, 0).to_bytes()).await;
                // Long enough for the source to read it.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        } => true,
        item = src.next() => panic!("{item:?}"),
        () = tokio::time::sleep(Duration::from_secs(secs)) => false,
    }
}

#[test]
fn a_cancelled_login_counts_and_its_wait_is_kept() {
    paused(async {
        let mut r = rig();
        for n in 1..=3 {
            assert!(cancel_after_login(&mut r, 10, None).await);
            assert_eq!(r.src.unconfirmed_logins(), n);
        }
        assert_eq!(r.time.ms(), 5_000);
        // Cancelling the wait again and again does not shorten it.
        for _ in 0..89 {
            assert!(!cancel_after_login(&mut r, 10, None).await);
        }
        assert_eq!(r.src.last_error(), Some(&SessionError::Abandoned));
        assert!(matches!(r.src.state(), ConnectionState::Backoff { .. }));
        assert_eq!((r.dials(), r.src.counters().slowed_logins), (3, 1));
        assert!(cancel_after_login(&mut r, 11, None).await);
        assert_eq!(r.time.ms(), 905_000);
    });
}

/// Cancelled before the login: a failed attempt with a backoff, but not a login.
#[test]
fn an_attempt_cancelled_before_its_login_backs_off_and_does_not_count() {
    paused(async {
        let mut r = rig();
        let nonce_only = r.with_camera(|mut c| async move {
            c.read(1).await;
            std::future::pending::<()>().await;
        });
        let one_second = tokio::time::timeout(Duration::from_secs(1), nonce_only).await;
        assert!(one_second.is_err());
        assert_eq!(r.src.unconfirmed_logins(), 0);
        r.connect().await;
        assert_eq!(r.time.ms(), 3_000);
        assert_eq!(r.src.last_error(), Some(&SessionError::Abandoned));
    });
}

#[test]
fn a_held_refusal_survives_a_cancelled_next() {
    paused(async {
        let mut r = rig();
        assert!(cancel_after_login(&mut r, 1, Some(401)).await);
        assert_eq!(r.src.next().await, Err(SourceError::CredentialsRefused));
        assert_eq!(r.src.last_error(), Some(&SessionError::LoginRefused(401)));
        assert_eq!((r.dials(), r.src.counters().slowed_logins), (1, 0));
    });
}

/// Without a refusal the source is just closed, and the attempt is on record as abandoned.
#[test]
fn close_settles_an_attempt_that_a_cancelled_next_left_open() {
    paused(async {
        let mut r = rig();
        assert!(cancel_after_login(&mut r, 1, None).await);
        r.src.close().await;
        assert_eq!(r.src.next().await, Err(SourceError::Closed));
        assert_eq!(r.src.last_error(), Some(&SessionError::Abandoned));
        assert_eq!((r.dials(), r.src.unconfirmed_logins()), (1, 1));

        // A connection that was up is no open attempt, however often it is closed.
        let mut r = rig();
        let _camera = r.connect().await;
        for _ in 0..2 {
            r.src.close().await;
            assert_eq!(r.src.last_error(), None);
        }
        assert_eq!(r.src.next().await, Err(SourceError::Closed));
    });
}

/// Cancelled in the subscription: the login was accepted, so it is no unconfirmed one.
#[test]
fn an_attempt_cancelled_after_the_200_is_confirmed() {
    paused(async {
        let mut r = rig();
        let both = r.with_camera(|mut c| async move {
            c.until_subscribe().await;
            std::future::pending::<()>().await;
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(1), both)
                .await
                .is_err()
        );
        assert_eq!(r.src.unconfirmed_logins(), 0);
        let mut camera = r.connect().await;
        advance(5).await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
    });
}
