//! The request, the challenge and what each answer means (ADR 0012 5.2, note 2, 3, 10).

use std::sync::{Arc, Mutex};

use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{SignalSource as _, SourceError, SourceItem};
use wardenlens_dahua::{ChallengeError, ContentTypeError, SessionError, Step};

use crate::rig::{
    Camera, HOST, NONCE, OK, PASSWORD, Policy, REALM, USER, Vault, cam, challenge, paused, rig,
    rig_for, run, status, target, unauthorized,
};

const BASIC: &str = "Basic realm=\"Device_CGI\"";

#[test]
fn a_digest_challenge_is_answered_on_the_same_connection() {
    paused(async {
        let mut r = rig();
        r.connect().await;
        assert_eq!((r.dials(), r.src.unconfirmed_logins()), (1, 0));
        assert!(matches!(r.src.state(), ConnectionState::Streaming { .. }));
    });
}

/// A camera that closes after its 401 (note 3.1, `Connection: close`) gets the answer on a new
/// connection, which is a new request to the connector.
#[test]
fn the_answer_goes_out_on_a_new_connection_when_the_camera_closes_the_first() {
    let endings = [
        "Connection: close\r\nContent-Length: 0\r\n\r\n",
        "Connection: close\r\n\r\nto the end",
        "Content-Length: 8193\r\n\r\n",
        "Content-Length: 5\r\n\r\nshort",
    ];
    paused(async move {
        for (n, ending) in endings.into_iter().enumerate() {
            let mut r = rig();
            let (src, cameras) = r.parts();
            let (item, ()) = tokio::join!(src.next(), async {
                let mut first = Camera::new(cameras.recv().await.expect("a connection"));
                first.read_plain().await;
                let c = challenge(NONCE);
                first
                    .send(&format!(
                        "HTTP/1.1 401 No\r\nWWW-Authenticate: {c}\r\n{ending}"
                    ))
                    .await;
                if n == 2 {
                    first.send(&"x".repeat(8193)).await;
                }
                if n != 3 {
                    tokio::io::AsyncWriteExt::shutdown(&mut first.wire)
                        .await
                        .unwrap();
                    let mut second = Camera::new(cameras.recv().await.expect("a second"));
                    first.closed().await;
                    second.read_digest(NONCE).await;
                    second.send(OK).await;
                    return;
                }
                first.read_digest(NONCE).await;
                first.send(OK).await;
            });
            assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{ending}");
            assert_eq!(r.dials(), if n == 3 { 1 } else { 2 }, "{ending}");
        }
    });
}

/// A 401 whose body never ends costs a second, not the attempt.
#[test]
fn a_401_that_never_ends_does_not_hold_the_attempt() {
    paused(async {
        let mut r = rig();
        let (src, cameras) = r.parts();
        let (item, ()) = tokio::join!(src.next(), async {
            let mut first = Camera::new(cameras.recv().await.expect("a connection"));
            first.read_plain().await;
            let c = challenge(NONCE);
            first
                .send(&format!("HTTP/1.1 401 No\r\nWWW-Authenticate: {c}\r\n\r\n"))
                .await;
            let mut second = Camera::new(cameras.recv().await.expect("a second"));
            second.read_digest(NONCE).await;
            second.send(OK).await;
        });
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert_eq!(r.time.ms(), 1_000);
    });
}

/// A camera that says nothing about closing and then closes on the second request: one attempt is
/// lost, and from then on every answer goes out on a new connection.
#[test]
fn a_connection_closed_under_the_answer_is_not_reused_again() {
    paused(async {
        let mut r = rig();
        let (src, cameras) = r.parts();
        let (item, ()) = tokio::join!(src.next(), async {
            Camera::new(cameras.recv().await.expect("a connection"))
                .until_login()
                .await;
            let mut first = Camera::new(cameras.recv().await.expect("a retry"));
            first.read_plain().await;
            first.send(&unauthorized(&[&challenge("n2")])).await;
            let mut second = Camera::new(cameras.recv().await.expect("a new connection"));
            second.read_digest("n2").await;
            second.send(OK).await;
        });
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert_eq!((r.dials(), r.time.ms()), (3, 2_000));
        assert_eq!(r.src.unconfirmed_logins(), 0);
    });
}

/// Only a close under a second request says that: a login lost on a connection of its own does
/// not.
#[test]
fn a_login_lost_on_its_own_connection_does_not_stop_the_reuse() {
    paused(async {
        let mut r = rig();
        let (src, cameras) = r.parts();
        let (item, ()) = tokio::join!(src.next(), async {
            let mut first = Camera::new(cameras.recv().await.expect("a connection"));
            first.read_plain().await;
            let closing = unauthorized(&[&challenge(NONCE)])
                .replace("Content-Length", "Connection: close\r\nContent-Length");
            first.send(&closing).await;
            let mut second = Camera::new(cameras.recv().await.expect("a second"));
            second.read_digest(NONCE).await;
            drop(second);
            let mut third = Camera::new(cameras.recv().await.expect("a retry"));
            third.accept().await;
        });
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert_eq!(r.dials(), 3);
    });
}

/// Some cameras issue the same nonce again and refuse a repeated count (note 10.3).
#[test]
fn a_nonce_seen_again_is_answered_with_the_next_count() {
    paused(async {
        let mut r = rig();
        let counts = Arc::new(Mutex::new(Vec::new()));
        let nonces = ["a", "a", "a", "b", "a"];
        run(&mut r, 100, |mut c| {
            let counts = counts.clone();
            async move {
                let nonce = nonces[counts.lock().unwrap().len().min(4)];
                c.read_plain().await;
                c.send(&unauthorized(&[&challenge(nonce)])).await;
                let request = c.read_digest(nonce).await;
                let count = request.param("nc").unwrap().to_owned();
                counts.lock().unwrap().push(count);
                c.send(OK).await;
            }
        })
        .await;
        let want = ["00000001", "00000002", "00000003", "00000001", "00000001"];
        assert_eq!(counts.lock().unwrap()[..5], want);
    });
}

/// A Basic login in between answers no nonce and does not start the count over.
#[test]
fn a_basic_login_does_not_reset_the_nonce_count() {
    paused(async {
        let mut r = rig_for(target().with_allow_basic_auth(true));
        let logins = Arc::new(Mutex::new(Vec::new()));
        run(&mut r, 8, |mut c| {
            let logins = logins.clone();
            async move {
                c.read_plain().await;
                let digest = challenge(NONCE);
                let basic = logins.lock().unwrap().len() == 1;
                c.send(&unauthorized(&[if basic { BASIC } else { &digest }]))
                    .await;
                let request = c.try_read().await.expect("a login");
                logins
                    .lock()
                    .unwrap()
                    .push(request.param("nc").map(str::to_owned));
                c.send(OK).await;
            }
        })
        .await;
        let want = [Some("00000001".to_owned()), None, Some("00000002".into())];
        assert_eq!(logins.lock().unwrap()[..], want);
    });
}

/// A camera that asks for no login is accepted, and no credential is sent.
#[test]
fn a_200_without_a_challenge_is_accepted() {
    paused(async {
        let mut r = rig();
        let (item, ()) = r
            .with_camera(|mut c| async move {
                c.read_plain().await;
                c.send(OK).await;
            })
            .await;
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
    });
}

// ---- Basic ----

/// The opt-in is off: nothing is sent, it is no refusal, and the retries keep the backoff.
#[test]
fn a_basic_only_camera_is_refused_without_the_opt_in_and_retried_slowly() {
    paused(async {
        let mut r = rig();
        let (at, ended) = run(&mut r, 3_600, |mut c| async move {
            c.read_plain().await;
            c.send(&unauthorized(&[BASIC])).await;
            c.closed().await;
        })
        .await;
        assert_eq!(ended, None);
        assert_eq!(at[..6], [0, 2_000, 5_000, 11_000, 23_000, 45_500]);
        assert!(at.windows(2).skip(4).all(|w| w[1] - w[0] == 22_500));
        let want = SessionError::Challenge(ChallengeError::BasicNotAllowed);
        assert_eq!(r.src.last_error(), Some(&want));
        assert_eq!(r.src.unconfirmed_logins(), 0);
    });
}

#[test]
fn with_the_opt_in_basic_is_answered_and_a_401_to_it_is_final() {
    paused(async {
        let allowed = || rig_for(target().with_allow_basic_auth(true));
        for accepted in [true, false] {
            let mut r = allowed();
            let (item, login) = r
                .with_camera(|mut c| async move {
                    c.read_plain().await;
                    c.send(&unauthorized(&[BASIC])).await;
                    let login = c.try_read().await.expect("a login");
                    let answer = if accepted {
                        OK.to_owned()
                    } else {
                        unauthorized(&[BASIC])
                    };
                    c.send(&answer).await;
                    login
                })
                .await;
            // base64 of "wl-user:correct horse"
            assert_eq!(login.authorization(), "Basic d2wtdXNlcjpjb3JyZWN0IGhvcnNl");
            if accepted {
                assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
            } else {
                assert_eq!(item, Err(SourceError::CredentialsRefused));
            }
        }
        // Digest is used when it is on offer, whatever the opt-in says.
        let mut r = allowed();
        let (item, ()) = r
            .with_camera(|mut c| async move {
                c.read_plain().await;
                c.send(&unauthorized(&[BASIC, &challenge(NONCE)])).await;
                c.read_digest(NONCE).await;
                c.send(OK).await;
            })
            .await;
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
    });
}

// ---- failures ----

/// Every way an attempt fails before a credential is sent: typed, never a refusal, and retried
/// after the first backoff.
#[test]
fn a_failure_before_the_login_is_no_refusal() {
    let html = OK.replace("multipart/x-mixed-replace", "text/html");
    let table = [
        (status(403), SessionError::Rejected(403)),
        (status(404), SessionError::Rejected(404)),
        (
            "HTTP/1.1 302 Found\r\nLocation: http://192.0.2.99/\r\nContent-Length: 0\r\n\r\n"
                .into(),
            SessionError::Rejected(302),
        ),
        (
            status(401),
            SessionError::Challenge(ChallengeError::Missing),
        ),
        (
            unauthorized(&["Bearer"]),
            SessionError::Challenge(ChallengeError::Unsupported),
        ),
        (
            unauthorized(&[&format!("Digest x=\"{}\"", "y".repeat(1_100))]),
            SessionError::Challenge(ChallengeError::TooLong),
        ),
        (
            html,
            SessionError::ContentType(ContentTypeError::NotMixedReplace),
        ),
        ("SSH-2.0-x\r\n\r\n".into(), SessionError::BadResponse),
        (String::new(), SessionError::PeerClosed),
        ("HTTP/1.1 200 OK\r\nCont".into(), SessionError::PeerClosed),
    ];
    paused(async move {
        for (reply, want) in table {
            let mut r = rig();
            let (at, ended) = run(&mut r, 3, |mut c| {
                let reply = reply.clone();
                async move {
                    c.read_plain().await;
                    c.send(&reply).await;
                }
            })
            .await;
            assert_eq!((at, ended), (vec![0, 2_000], None), "{want:?}");
            assert_eq!(r.src.last_error(), Some(&want));
            assert_eq!(r.src.unconfirmed_logins(), 0);
        }
    });
}

/// The deadlines are absolute: bytes that do not finish the head do not move them.
#[test]
fn a_connector_or_camera_that_does_not_answer_is_given_up() {
    paused(async {
        let mut r = rig();
        r.set_policy(Policy::Hang);
        let wait = std::time::Duration::from_millis(3_001);
        assert!(tokio::time::timeout(wait, r.src.next()).await.is_err());
        let timeout = |step| Some(SessionError::Timeout(step));
        assert_eq!(r.src.last_error().cloned(), timeout(Step::Connect));

        let mut r = rig();
        let (at, _) = run(&mut r, 13, |mut c| async move {
            use tokio::io::AsyncWriteExt as _;
            c.read_plain().await;
            c.send("HTTP/1.1 200 OK\r\nX: ").await;
            while c.wire.write_all(b"y").await.is_ok() {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        })
        .await;
        assert_eq!(at, [0, 12_000]);
        assert_eq!(r.src.last_error().cloned(), timeout(Step::ResponseHead));
    });
}

#[test]
fn without_a_credential_nothing_is_dialled() {
    paused(async {
        for (vault, want) in [
            (Vault::Empty, SessionError::NoCredential),
            (Vault::Broken, SessionError::CredentialUnavailable),
        ] {
            let mut r = rig();
            *r.vault.lock().unwrap() = vault;
            run(&mut r, 60, |_| async {}).await;
            assert_eq!((r.requests(), r.src.last_error()), (0, Some(&want)));
            *r.vault.lock().unwrap() = Vault::Has;
            r.connect().await;
        }
    });
}

// ---- the egress policy ----

#[test]
fn a_denial_ends_the_source_and_an_outage_does_not() {
    paused(async {
        for policy in [Policy::DenyMode, Policy::DenyAddress] {
            let mut r = rig();
            r.set_policy(policy);
            for _ in 0..10 {
                assert_eq!(r.src.next().await, Err(SourceError::EgressDenied));
                crate::rig::advance(60_000).await;
            }
            assert_eq!((r.requests(), r.dials()), (1, 0));
        }
        let mut r = rig();
        r.set_policy(Policy::Unreachable);
        run(&mut r, 60, |_| async {}).await;
        assert!(r.requests() > 3);
        r.set_policy(Policy::Dial);
        r.connect().await;
    });
}

/// Every reconnect asks again, so a mode that was lowered meanwhile is honoured.
#[test]
fn a_denial_after_a_good_connection_ends_the_source() {
    paused(async {
        let mut r = rig();
        drop(r.connect().await);
        r.set_policy(Policy::DenyMode);
        assert!(matches!(r.item().await, SourceItem::Lost { .. }));
        assert_eq!(r.src.next().await, Err(SourceError::EgressDenied));
        assert_eq!((r.requests(), r.dials()), (2, 1));
    });
}

// ---- what is shown ----

/// Nothing secret in any `Debug`, `Display` or log line, for a session that works, one that is
/// refused and one that breaks.
#[test]
fn no_secret_or_host_reaches_an_error_a_debug_output_or_the_log() {
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Log::default();
    let sink = log.clone();
    paused(async move {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
            .with_writer(move || sink.clone())
            .finish();
        let _guard = tracing_subscriber::util::SubscriberInitExt::set_default(subscriber);
        let mut shown = String::new();
        let mut secrets = vec![HOST.to_owned(), "8080".to_owned(), USER.to_owned()];
        secrets.extend([PASSWORD, NONCE, REALM, "d2wtdXNlcj", "display-name"].map(str::to_owned));
        for answer in [
            status(401),
            "junk display-name\r\n\r\n".to_owned(),
            OK.to_owned(),
        ] {
            let mut r = rig();
            let login = Arc::new(Mutex::new(None));
            run(&mut r, 1, |mut c| {
                let (login, answer) = (login.clone(), answer.clone());
                async move {
                    *login.lock().unwrap() = Some(c.until_login().await);
                    c.send(&answer).await;
                }
            })
            .await;
            let login = login.lock().unwrap().take().expect("a login");
            for name in ["response", "cnonce"] {
                secrets.push(login.param(name).unwrap().to_owned());
            }
            shown = format!("{shown} {:?} {:#?} {:?}", r.src, r.src, target());
            if let Some(e) = r.src.last_error() {
                shown = format!("{shown} {e} {e:?} {e:#?}");
            }
        }
        assert!(shown.contains(cam().as_str()) && shown.contains("LoginRefused(401)"));
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        for secret in &secrets {
            assert!(!shown.contains(secret), "{secret} in {shown}");
            assert!(!log.contains(secret), "{secret} in {log}");
        }
    });
}
