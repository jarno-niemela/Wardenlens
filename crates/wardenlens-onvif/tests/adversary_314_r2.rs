//! Adversarial tests for ticket #314 round 2, through the public API only: namespace resolution
//! of topics against a real camera envelope, and the renewal schedule against the lifetime the
//! camera granted. A loopback fake camera on 127.0.0.1, injected wall and monotonic clocks, a
//! paused `tokio` clock on its own thread with a real-time `recv_timeout` hang guard (TEST-5).
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::panic,
    reason = "test code"
)]

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wardenlens_core::camera::{CameraId, Credential, Host};
use wardenlens_core::connection::JitterSource;
use wardenlens_core::events::{EventKind, SignalSource, SignalState, SourceError, SourceItem};
use wardenlens_core::time::{Clock, MonoMs, MonotonicClock, Timestamp};
use wardenlens_onvif::{ClientConfig, OnvifClient, PullPointSource};

// ---- hang guard ----

/// Runs `test` on a paused current-thread runtime on its own thread; fails after 30 s of real
/// time (a hang guard only, never a branch selector).
fn paused<F>(test: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .expect("runtime")
                .block_on(test);
        }));
        let _ = tx.send(outcome);
    });
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(e) => panic!("hung for 30 s of real time: {e}"),
    }
}

// ---- clocks ----

#[derive(Clone)]
struct Wall(Arc<AtomicI64>);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Clone)]
struct Mono(Arc<AtomicU64>);
impl MonotonicClock for Mono {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.load(Ordering::SeqCst))
    }
}

struct Zero;
impl JitterSource for Zero {
    fn next_u64(&mut self) -> u64 {
        0
    }
}

const WALL0: i64 = 1_700_000_000_000;
const MONO0: u64 = 1_000;

// ---- the fake camera ----

/// A reply; `hold_ms` is how long the camera "held" the request (a long poll): the fake moves the
/// injected monotonic clock forward by that much before it answers.
#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
    hold_ms: u64,
}

#[derive(Default)]
struct Queues {
    create: VecDeque<Reply>,
    pull: VecDeque<Reply>,
    renew: VecDeque<Reply>,
}

struct Fake {
    addr: SocketAddr,
    /// `(kind, monotonic ms at arrival)` of every request.
    log: Arc<Mutex<Vec<(&'static str, u64)>>>,
    q: Arc<Mutex<Queues>>,
}

fn kind_of(req: &str) -> &'static str {
    if req.contains("/CreatePullPointSubscriptionRequest\"") {
        "create"
    } else if req.contains("/PullMessagesRequest\"") {
        "pull"
    } else if req.contains("/RenewRequest\"") {
        "renew"
    } else {
        "other"
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some(end) = text.find("\r\n\r\n") {
            let len = text[..end]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if buf.len() >= end + 4 + len {
                return Some(text);
            }
        }
    }
}

async fn spawn_fake(mono: Arc<AtomicU64>) -> Fake {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let q = Arc::new(Mutex::new(Queues::default()));
    let (ll, qq) = (log.clone(), q.clone());
    let port = addr.port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let (ll, qq, mono) = (ll.clone(), qq.clone(), mono.clone());
            tokio::spawn(async move {
                let Some(request) = read_request(&mut stream).await else {
                    return;
                };
                let kind = kind_of(&request);
                ll.lock().unwrap().push((kind, mono.load(Ordering::SeqCst)));
                let reply = {
                    let mut q = qq.lock().unwrap();
                    let queue = match kind {
                        "create" => &mut q.create,
                        "pull" => &mut q.pull,
                        _ => &mut q.renew,
                    };
                    queue.pop_front()
                };
                let Some(reply) = reply else {
                    drop(stream);
                    return;
                };
                mono.fetch_add(reply.hold_ms, Ordering::SeqCst);
                let body = reply.body.replace("@PORT@", &port.to_string());
                let head = format!(
                    "HTTP/1.1 {} X\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Fake { addr, log, q }
}

impl Fake {
    fn queue(&self, create: Vec<Reply>, pull: Vec<Reply>, renew: Vec<Reply>) {
        let mut q = self.q.lock().unwrap();
        q.create.extend(create);
        q.pull.extend(pull);
        q.renew.extend(renew);
    }

    fn log(&self) -> Vec<(&'static str, u64)> {
        self.log.lock().unwrap().clone()
    }
}

// ---- SOAP bodies ----

/// The namespace declarations of a gSOAP envelope exactly as the owner's Tapo camera sends them
/// (`spikes/s1-cameras/results/events/tapo-motion.xml`): 27 of them, `tns1` is the 19th.
const GSOAP_NS: &str = r#"xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope" xmlns:SOAP-ENC="http://www.w3.org/2003/05/soap-encoding" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsdd="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:chan="http://schemas.microsoft.com/ws/2005/02/duplex" xmlns:wsse="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd" xmlns:wsu="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd" xmlns:wsa5="http://www.w3.org/2005/08/addressing" xmlns:xmime="http://tempuri.org/xmime.xsd" xmlns:xop="http://www.w3.org/2004/08/xop/include" xmlns:wsrfbf="http://docs.oasis-open.org/wsrf/bf-2" xmlns:wstop="http://docs.oasis-open.org/wsn/t-1" xmlns:wsrfr="http://docs.oasis-open.org/wsrf/r-2" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:ter="http://www.onvif.org/ver10/error" xmlns:tns1="http://www.onvif.org/ver10/topics" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:tmd="http://www.onvif.org/ver10/deviceIO/wsdl" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:tdn="http://www.onvif.org/ver10/network/wsdl" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl" xmlns:trp="http://www.onvif.org/ver10/replay/wsdl" xmlns:tan="http://www.onvif.org/ver20/analytics/wsdl""#;

/// A short, conventional envelope (the style the implementer's tests use).
const SHORT_NS: &str = r#"xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa5="http://www.w3.org/2005/08/addressing" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tns1="http://www.onvif.org/ver10/topics""#;

fn env(ns: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><SOAP-ENV:Envelope {ns}><SOAP-ENV:Body>{body}</SOAP-ENV:Body></SOAP-ENV:Envelope>"#
    )
}

fn ok(body: String) -> Reply {
    Reply {
        status: 200,
        body,
        hold_ms: 0,
    }
}

fn held(mut r: Reply, ms: u64) -> Reply {
    r.hold_ms = ms;
    r
}

fn create_with_times(ns: &str, current: &str, termination: &str) -> Reply {
    ok(env(
        ns,
        &format!(
            "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa5:Address>http://127.0.0.1:@PORT@/onvif/PullSubManager</wsa5:Address></tev:SubscriptionReference>\
             <wsnt:CurrentTime>{current}</wsnt:CurrentTime><wsnt:TerminationTime>{termination}</wsnt:TerminationTime></tev:CreatePullPointSubscriptionResponse>"
        ),
    ))
}

fn create_good(ns: &str) -> Reply {
    create_with_times(ns, "2026-11-23T07:44:43Z", "2026-11-23T07:45:43Z")
}

fn motion(value: &str) -> String {
    format!(
        "<wsnt:NotificationMessage><wsnt:Topic Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\">tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic>\
         <wsnt:Message><tt:Message PropertyOperation=\"Changed\" UtcTime=\"2026-11-23T07:44:46Z\"><tt:Source><tt:SimpleItem Value=\"MyMotionDetectorRule\" Name=\"Rule\"></tt:SimpleItem></tt:Source>\
         <tt:Data><tt:SimpleItem Value=\"{value}\" Name=\"IsMotion\"></tt:SimpleItem></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

fn pull(ns: &str, notes: &[String]) -> Reply {
    ok(env(
        ns,
        &format!(
            "<tev:PullMessagesResponse><tev:CurrentTime>2026-11-23T07:44:43Z</tev:CurrentTime><tev:TerminationTime>2026-11-23T07:45:43Z</tev:TerminationTime>{}</tev:PullMessagesResponse>",
            notes.concat()
        ),
    ))
}

// ---- the rig ----

struct Rig {
    fake: Fake,
    mono: Arc<AtomicU64>,
    src: PullPointSource<Wall, Mono, Zero>,
}

fn fast() -> ClientConfig {
    let mut c = ClientConfig::default();
    c.connect_timeout = Duration::from_secs(5);
    c.request_timeout = Duration::from_secs(15);
    c.body_timeout = Duration::from_secs(15);
    c
}

async fn rig() -> Rig {
    let mono = Arc::new(AtomicU64::new(MONO0));
    let fake = spawn_fake(mono.clone()).await;
    let client = OnvifClient::new(
        Host::new("127.0.0.1").unwrap(),
        NonZeroU16::new(fake.addr.port()).unwrap(),
        Some(Credential::new("adv314r2", SecretString::from("pw-r2"))),
    )
    .with_config(fast());
    let src = PullPointSource::new(
        client,
        CameraId::new("cam-adv-r2").unwrap(),
        Wall(Arc::new(AtomicI64::new(WALL0))),
        Mono(mono.clone()),
        Zero,
    );
    Rig { fake, mono, src }
}

impl Rig {
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        self.src.next().await
    }

    async fn item(&mut self) -> SourceItem {
        self.next().await.expect("an item")
    }

    fn advance(&self, ms: u64) {
        self.mono.fetch_add(ms, Ordering::SeqCst);
    }
}

fn is_signal(i: &SourceItem, kind: EventKind, state: SignalState) -> bool {
    matches!(i, SourceItem::Signal(s) if s.kind == kind && s.state == state)
}

// ---- topics in a real camera envelope ----

/// The owner's Tapo camera (ADR 0002 section 4, the only camera whose events were captured)
/// sends a gSOAP envelope with 27 namespace declarations on the root; `tns1` is the 19th. The
/// motion notification captured live must still be motion.
#[test]
fn the_captured_tapo_pull_reply_is_motion() {
    paused(async {
        let mut r = rig().await;
        let captured = include_str!("../../../spikes/s1-cameras/results/events/tapo-motion.xml");
        r.fake.queue(
            vec![create_good(GSOAP_NS)],
            vec![ok(captured.to_owned())],
            Vec::new(),
        );
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        let item = r.item().await;
        assert!(
            is_signal(&item, EventKind::Motion, SignalState::Active),
            "the live Tapo capture was not mapped: {item:?}; counters {:?}",
            r.src.counters()
        );
    });
}

/// The same with a synthetic notification, so the cause is pinned to the envelope: the same
/// notification maps in a short envelope and must map in the camera's long one.
#[test]
fn motion_maps_whatever_the_number_of_root_namespace_declarations() {
    paused(async {
        for (name, ns) in [
            ("short envelope", SHORT_NS),
            ("Tapo gSOAP envelope", GSOAP_NS),
        ] {
            let mut r = rig().await;
            r.fake.queue(
                vec![create_good(ns)],
                vec![pull(ns, &[motion("true")])],
                Vec::new(),
            );
            assert!(
                matches!(r.item().await, SourceItem::Connected { .. }),
                "{name}"
            );
            let item = r.item().await;
            assert!(
                is_signal(&item, EventKind::Motion, SignalState::Active),
                "{name}: {item:?}; counters {:?}",
                r.src.counters()
            );
        }
    });
}

/// A namespace URI written with character references is the same URI (XML 1.0 attribute-value
/// normalisation); a camera is free to escape it.
#[test]
fn a_topics_namespace_spelled_with_character_references_resolves() {
    paused(async {
        let ns = SHORT_NS.replace(
            r#"xmlns:tns1="http://www.onvif.org/ver10/topics""#,
            r#"xmlns:tns1="http&#x3A;//www.onvif.org&#47;ver10/topics""#,
        );
        let mut r = rig().await;
        r.fake.queue(
            vec![create_good(&ns)],
            vec![pull(&ns, &[motion("false")])],
            Vec::new(),
        );
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        let item = r.item().await;
        assert!(
            is_signal(&item, EventKind::Motion, SignalState::Inactive),
            "{item:?}"
        );
    });
}

// ---- renew before the granted termination ----

/// The camera grants 8 s. A notification comes back 3.9 s after the creation; the next pull is a
/// normal long poll that the camera holds for the full `PT5S`. The renewal is first considered
/// when that pull returns, at 8.9 s: after the subscription ended. The ticket: "renew is sent
/// before termination time".
#[test]
fn a_short_grant_is_renewed_before_it_lapses_when_a_pull_long_polls() {
    paused(async {
        let mut r = rig().await;
        r.fake.queue(
            vec![create_with_times(
                SHORT_NS,
                "2026-11-23T07:44:43Z",
                "2026-11-23T07:44:51Z",
            )],
            vec![
                held(pull(SHORT_NS, &[motion("true")]), 3_900),
                held(pull(SHORT_NS, &[]), 5_000),
                pull(SHORT_NS, &[motion("false")]),
            ],
            vec![ok(env(
                SHORT_NS,
                "<wsnt:RenewResponse><wsnt:TerminationTime>2026-11-23T07:45:00Z</wsnt:TerminationTime><wsnt:CurrentTime>2026-11-23T07:44:52Z</wsnt:CurrentTime></wsnt:RenewResponse>",
            ))],
        );
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        let created_at = r.fake.log()[0].1;
        assert!(is_signal(
            &r.item().await,
            EventKind::Motion,
            SignalState::Active
        ));
        let _ = r.item().await;
        let log = r.fake.log();
        let renew_at = log
            .iter()
            .find(|(k, _)| *k == "renew")
            .map(|(_, t)| *t)
            .expect("a renew");
        assert!(
            renew_at < created_at + 8_000,
            "renew sent {} ms after a creation granted 8 s; log {log:?}",
            renew_at - created_at
        );
    });
}

/// `CurrentTime` is optional in a WS-BaseNotification `RenewResponse`. A camera that granted 10 s
/// at creation and answers the renewal with a `TerminationTime` 10 s after the renewal (on its
/// clock, known from the creation reply) still grants 10 s; the source must not fall back to a
/// 30 s interval and let the subscription lapse.
#[test]
fn a_renew_reply_without_current_time_does_not_stretch_a_short_grant() {
    paused(async {
        let mut r = rig().await;
        r.fake.queue(
            vec![create_with_times(
                SHORT_NS,
                "2026-11-23T07:44:40Z",
                "2026-11-23T07:44:50Z",
            )],
            vec![
                pull(SHORT_NS, &[motion("true")]),
                pull(SHORT_NS, &[motion("false")]),
                pull(SHORT_NS, &[motion("true")]),
            ],
            vec![
                // Sent 6 s after the creation: camera time 07:44:46, grant 10 s.
                ok(env(
                    SHORT_NS,
                    "<wsnt:RenewResponse><wsnt:TerminationTime>2026-11-23T07:44:56Z</wsnt:TerminationTime></wsnt:RenewResponse>",
                )),
                ok(env(
                    SHORT_NS,
                    "<wsnt:RenewResponse><wsnt:TerminationTime>2026-11-23T07:45:06Z</wsnt:TerminationTime></wsnt:RenewResponse>",
                )),
            ],
        );
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        r.advance(6_000);
        let _ = r.item().await; // renew, then a pull
        r.advance(11_000); // past the 10 s granted by that renewal
        let _ = r.item().await;
        let kinds: Vec<_> = r.fake.log().into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            kinds,
            ["create", "renew", "pull", "renew", "pull"],
            "pulled 11 s after a renewal that granted 10 s, without renewing"
        );
    });
}
