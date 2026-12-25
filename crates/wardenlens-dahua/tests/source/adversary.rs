//! Adversary attacks of #318: a camera that answers at random, judged by its own login log, and
//! an independent reading of the Digest answer.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use proptest::prelude::*;
use tokio::io::AsyncWriteExt as _;
use wardenlens_core::events::{SignalSource as _, SignalState, SourceError, SourceItem};
use wardenlens_dahua::SessionError;

use crate::rig::{
    Camera, NONCE, OK, PASSWORD, Request, Rig, Time, URI, USER, challenge, event, lost, motion,
    paused, rig, rig_for, status, target, unauthorized,
};

/// How the camera treats one request that carries the credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Close,
    Silence,
    HalfHead,
    Interim,
    Junk,
    Status(u16),
    Redirect,
    /// 401, a new nonce and `stale=true`.
    Stale,
    /// 401, `stale=true`, but the nonce that was just answered.
    StaleSame,
    Unauthorized,
    /// A refusal that arrives in two halves, 3 s apart.
    SlowUnauthorized,
    Forbidden,
    Html,
    /// 200, a motion that never stops, then a close after so many seconds.
    Stream(u64),
}

fn reply() -> impl Strategy<Value = Reply> {
    prop_oneof![
        4 => prop_oneof![
            Just(Reply::Close), Just(Reply::Silence), Just(Reply::HalfHead), Just(Reply::Interim),
            Just(Reply::Junk), Just(Reply::Status(500)), Just(Reply::Status(407)), Just(Reply::Redirect),
        ],
        3 => Just(Reply::Stale),
        1 => prop_oneof![
            Just(Reply::StaleSame), Just(Reply::Unauthorized), Just(Reply::SlowUnauthorized),
            Just(Reply::Forbidden),
        ],
        2 => prop_oneof![Just(Reply::Html), Just(Reply::Stream(0)), Just(Reply::Stream(45))],
    ]
}

#[derive(Debug, Clone)]
struct Login {
    at: u64,
    /// The first login of its attempt: the source asked without a credential before it.
    first: bool,
    reply: Reply,
}

struct Shared {
    log: Mutex<Vec<Login>>,
    replies: Vec<Reply>,
    basic: bool,
    asked: Mutex<bool>,
}

fn offer(basic: bool, nonce: &str) -> String {
    if basic {
        "Basic realm=\"x\"".to_owned()
    } else {
        challenge(nonce)
    }
}

/// One connection of the random camera.
async fn serve(mut c: Camera, s: Arc<Shared>, time: Time) {
    while let Some(request) = c.try_read().await {
        assert_eq!(request.line(), format!("GET {URI} HTTP/1.1"));
        if request.header("authorization").is_none() {
            *s.asked.lock().unwrap() = true;
            // The caller may have dropped the attempt meanwhile.
            let text = unauthorized(&[&offer(s.basic, NONCE)]);
            if c.wire.write_all(text.as_bytes()).await.is_err() {
                return;
            }
            continue;
        }
        let reply = {
            let mut log = s.log.lock().unwrap();
            let reply = s.replies[log.len() % s.replies.len()];
            let first = std::mem::replace(&mut *s.asked.lock().unwrap(), false);
            log.push(Login {
                at: time.ms(),
                first,
                reply,
            });
            reply
        };
        let n = s.log.lock().unwrap().len();
        let _ = match reply {
            Reply::Close => return,
            Reply::Silence => return drop(c.try_read().await),
            Reply::HalfHead => {
                let _ = c.wire.write_all(b"HTTP/1.1 401 Unauth").await;
                return drop(c.try_read().await);
            }
            Reply::Interim => {
                let _ = c.wire.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
                return drop(c.try_read().await);
            }
            Reply::Junk => c.wire.write_all(b"\0\xff\r\n\r\n").await,
            Reply::Status(code) => c.wire.write_all(status(code).as_bytes()).await,
            Reply::Redirect => {
                let head =
                    "HTTP/1.1 302 F\r\nLocation: http://192.0.2.99/\r\nContent-Length: 0\r\n\r\n";
                c.wire.write_all(head.as_bytes()).await
            }
            Reply::Stale | Reply::StaleSame => {
                let nonce = if reply == Reply::Stale {
                    format!("s{n}")
                } else {
                    request.param("nonce").unwrap_or(NONCE).to_owned()
                };
                let text = unauthorized(&[&(offer(s.basic, &nonce) + ", stale=true")]);
                c.wire.write_all(text.as_bytes()).await
            }
            Reply::Unauthorized => {
                let text = unauthorized(&[&offer(s.basic, &format!("u{n}"))]);
                c.wire.write_all(text.as_bytes()).await
            }
            Reply::SlowUnauthorized => {
                let _ = c.wire.write_all(b"HTTP/1.1 401 Una").await;
                tokio::time::sleep(Duration::from_secs(3)).await;
                c.wire
                    .write_all(b"uthorized\r\nContent-Length: 0\r\n\r\n")
                    .await
            }
            Reply::Forbidden => c.wire.write_all(status(403).as_bytes()).await,
            Reply::Html => {
                let head = OK.replace("multipart/x-mixed-replace", "text/html");
                c.wire.write_all(head.as_bytes()).await
            }
            Reply::Stream(secs) => {
                let _ = c
                    .wire
                    .write_all((OK.to_owned() + &event("Start", 0)).as_bytes())
                    .await;
                tokio::time::sleep(Duration::from_secs(secs)).await;
                return;
            }
        };
    }
}

/// Runs the source for `secs`; `patience` cuts every wait of the caller short, in turn.
async fn drive(
    r: &mut Rig,
    secs: u64,
    s: &Arc<Shared>,
    patience: &[u64],
) -> (Vec<SourceItem>, Option<SourceError>) {
    let time = r.time.clone();
    let (src, cameras) = r.parts();
    let mut items = Vec::new();
    let ended = {
        let camera = async {
            loop {
                let wire = cameras.recv().await.expect("a connection");
                serve(Camera::new(wire), s.clone(), time.clone()).await;
            }
        };
        let source = async {
            for n in 0_usize.. {
                let next = if patience.is_empty() {
                    src.next().await
                } else {
                    let wait = Duration::from_millis(patience[n % patience.len()]);
                    match tokio::time::timeout(wait, src.next()).await {
                        Ok(next) => next,
                        Err(_) => continue,
                    }
                };
                match next {
                    Ok(item) => items.push(item),
                    Err(e) => return e,
                }
            }
            unreachable!()
        };
        tokio::time::timeout(Duration::from_secs(secs), async {
            tokio::select! { e = source => e, () = camera => unreachable!() }
        })
        .await
        .ok()
    };
    (items, ended)
}

fn check_items(items: &[SourceItem]) {
    let mut up = false;
    let mut level = None;
    for item in items {
        match item {
            SourceItem::Connected { .. } => {
                assert!(!up, "Connected twice: {items:?}");
                (up, level) = (true, None);
            }
            SourceItem::Lost { .. } => {
                assert!(up, "Lost without Connected: {items:?}");
                up = false;
            }
            SourceItem::Signal(s) => {
                assert!(up, "a signal without a connection: {items:?}");
                let on = matches!(s.state, SignalState::Active);
                assert_ne!(level, Some(on), "{items:?}");
                level = Some(on);
            }
            other => panic!("{other:?}"),
        }
    }
}

/// The bounds of ADR 0012 5.2 (amended by #318), from the camera's log alone.
fn check_logins(log: &[Login], basic: bool) {
    let mut unconfirmed = 0;
    for (i, login) in log.iter().enumerate() {
        if login.first {
            if i > 0 && unconfirmed >= 2 {
                assert!(
                    login.at - log[i - 1].at >= 900_000,
                    "login {i} too early: {log:?}"
                );
            }
            unconfirmed += 1;
        } else {
            // A second login of the attempt: only after a stale Digest, and never a third.
            assert!(!basic && i > 0, "{log:?}");
            assert_eq!(log[i - 1].reply, Reply::Stale, "login {i}: {log:?}");
            assert!(log[i - 1].first, "a third login in an attempt: {log:?}");
        }
        if matches!(login.reply, Reply::Html | Reply::Stream(_)) {
            unconfirmed = 0;
        }
    }
}

/// The index of the first answer that is a refusal, if any.
fn refusal(log: &[Login], basic: bool) -> Option<usize> {
    log.iter().position(|l| match l.reply {
        Reply::StaleSame | Reply::Unauthorized | Reply::SlowUnauthorized | Reply::Forbidden => true,
        Reply::Stale => basic || !l.first,
        _ => false,
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(192))]

    /// Whatever sequence of answers comes, the first refusal is the last login, and the unclear
    /// ones keep their distance.
    #[test]
    fn no_sequence_of_answers_exceeds_the_login_bounds(
        replies in proptest::collection::vec(reply(), 1..12), basic in any::<bool>()
    ) {
        paused(async move {
            let mut r = rig_for(target().with_allow_basic_auth(basic));
            let s = Arc::new(Shared {
                log: Mutex::default(), replies, basic, asked: Mutex::default(),
            });
            let (items, ended) = drive(&mut r, 4 * 3_600, &s, &[]).await;
            let log = s.log.lock().unwrap().clone();
            assert!(!log.is_empty());
            check_items(&items);
            check_logins(&log, basic);
            match refusal(&log, basic) {
                Some(at) => {
                    assert_eq!(at + 1, log.len(), "a login after a refusal: {log:?}");
                    assert_eq!(ended, Some(SourceError::CredentialsRefused), "{log:?}");
                }
                None => assert_eq!(ended, None, "{log:?}"),
            }
        });
    }

    /// The same with a caller that drops `next` all the time. A refusal can be lost with the
    /// dropped future, but the distance between the logins stays.
    #[test]
    fn a_caller_that_drops_next_does_not_exceed_the_login_bounds(
        replies in proptest::collection::vec(reply(), 1..12),
        patience in proptest::collection::vec(
            prop_oneof![Just(0_u64), 1_u64..4_000, 4_000_u64..40_000], 1..8
        ).prop_filter("some time must pass", |p| p.iter().any(|ms| *ms > 0)),
    ) {
        // Every wait is at least 1 ms on the paused clock, so the run always gets to its end.
        let patience: Vec<u64> = patience.into_iter().map(|ms| ms.max(1)).collect();
        paused(async move {
            let mut r = rig();
            let s = Arc::new(Shared {
                log: Mutex::default(), replies, basic: false, asked: Mutex::default(),
            });
            let (items, _) = drive(&mut r, 3_600, &s, &patience).await;
            check_items(&items);
            check_logins(&s.log.lock().unwrap(), false);
        });
    }
}

/// Reads one quoted or bare parameter back, unescaped, without the driver's code.
fn read_back(header: &str, name: &str) -> Option<String> {
    let mut rest = header.strip_prefix("Digest ")?;
    loop {
        let (key, after) = rest.split_once('=')?;
        let mut value = String::new();
        let after = if let Some(quoted) = after.strip_prefix('"') {
            let mut chars = quoted.chars();
            loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => value.push(chars.next()?),
                    c => value.push(c),
                }
            }
            chars.as_str()
        } else {
            let end = after.find(',').unwrap_or(after.len());
            value.push_str(&after[..end]);
            &after[end..]
        };
        if key == name {
            return Some(value);
        }
        rest = after.strip_prefix(", ")?;
    }
}

fn hash_hex(sha: bool, text: &str) -> String {
    use md5::Digest as _;
    use std::fmt::Write as _;
    let bytes = if sha {
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, text.as_bytes())
            .as_ref()
            .to_vec()
    } else {
        md5::Md5::digest(text.as_bytes()).to_vec()
    };
    bytes.iter().fold(String::new(), |mut out, b| {
        write!(out, "{b:02x}").expect("hex");
        out
    })
}

fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Sends `field` as the challenge and returns the login.
async fn login_for(r: &mut Rig, field: String) -> Request {
    let (item, login) = r
        .with_camera(|mut c| async move {
            c.read_plain().await;
            c.send(&unauthorized(&[&field])).await;
            let login = c.try_read().await.expect("a login");
            c.send(OK).await;
            login
        })
        .await;
    assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
    login
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Text the camera chooses comes back as it was, inside its own parameter, and the answer is
    /// the one of RFC 7616 3.4.1; it adds no header line.
    #[test]
    fn hostile_challenge_text_stays_in_its_parameter(
        realm in "[ -~\t\u{e4}\u{202e}]{0,40}", nonce in "[ -~\u{20ac}]{1,40}",
        opaque in proptest::option::of("[ -~]{0,40}"), sha in any::<bool>(),
    ) {
        let mut field = format!(
            "Digest realm=\"{}\",nonce=\"{}\",qop=\"auth-int,auth\"", escaped(&realm), escaped(&nonce)
        );
        if let Some(o) = &opaque {
            field = field + ",opaque=\"" + &escaped(o) + "\"";
        }
        if sha {
            field += ",algorithm=SHA-256";
        }
        paused(async move {
            let request = login_for(&mut rig(), field).await;
            assert_eq!(request.0.trim_end().lines().count(), 3, "{}", request.0);
            let header = request.authorization();
            let get = |name| read_back(header, name);
            assert_eq!(get("realm").as_deref(), Some(&*realm));
            assert_eq!(get("nonce").as_deref(), Some(&*nonce));
            assert_eq!(get("opaque"), opaque);
            assert_eq!(get("algorithm").as_deref(), sha.then_some("SHA-256"));
            let a1 = hash_hex(sha, &format!("{USER}:{realm}:{PASSWORD}"));
            let a2 = hash_hex(sha, &format!("GET:{URI}"));
            let (nc, cnonce) = (get("nc").unwrap(), get("cnonce").unwrap());
            let want = hash_hex(sha, &format!("{a1}:{nonce}:{nc}:{cnonce}:auth:{a2}"));
            assert_eq!(get("response"), Some(want));
        });
    }
}

/// Two answers to the first request: the second is not taken for the verdict on a login that the
/// camera has not read, and costs no second login in the attempt.
#[test]
fn a_doubled_401_costs_at_most_one_login() {
    paused(async {
        let mut r = rig();
        let logins = Arc::new(Mutex::new(0));
        let seen = logins.clone();
        let (_, _) = crate::rig::run(&mut r, 1, |mut c| {
            let seen = seen.clone();
            async move {
                while let Some(request) = c.try_read().await {
                    if request.header("authorization").is_some() {
                        *seen.lock().unwrap() += 1;
                        c.send(OK).await;
                        return drop(c.try_read().await);
                    }
                    let twice = unauthorized(&[&challenge(NONCE)]).repeat(2);
                    if c.wire.write_all(twice.as_bytes()).await.is_err() {
                        return;
                    }
                }
            }
        })
        .await;
        assert_eq!(*logins.lock().unwrap(), 1, "{:?}", r.src.last_error());
        assert_eq!(r.src.last_error(), None);
    });
}

/// After a SHA-256 answer a stale 401 that offers only Basic gets no password, opt-in or not.
#[test]
fn a_stale_answer_never_leads_to_basic() {
    paused(async {
        for opt_in in [false, true] {
            let mut r = rig_for(target().with_allow_basic_auth(opt_in));
            let (item, ()) = r
                .with_camera(|mut c| async move {
                    c.read_plain().await;
                    let sha = challenge(NONCE) + ", algorithm=SHA-256";
                    c.send(&unauthorized(&[&sha, "Basic realm=\"x\""])).await;
                    let login = c.try_read().await.expect("a login");
                    assert_eq!(login.param("algorithm"), Some("SHA-256"));
                    c.send(&unauthorized(&[
                        "Basic realm=\"x\", stale=true, nonce=\"n2\"",
                    ]))
                    .await;
                    c.closed().await;
                })
                .await;
            assert_eq!(item, Err(SourceError::CredentialsRefused));
            assert_eq!(r.src.last_error(), Some(&SessionError::LoginRefused(401)));
        }
    });
}

/// The idle time is measured on the injected clock too: a host that slept through the timeout
/// finds a dead stream at once, and a motion ends with exactly one `Lost`.
#[test]
fn a_clock_jump_over_the_idle_time_ends_a_silent_stream_once() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.send(&event("Start", 0)).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        r.time
            .skew
            .fetch_add(3_600_000, std::sync::atomic::Ordering::SeqCst);
        let item = r.item().await;
        assert_eq!(item, lost(r.now()));
        assert_eq!(r.time.ms(), 3_600_000);
        camera.closed().await;
        r.connect().await;
        assert_eq!(r.dials(), 2);
    });
}
