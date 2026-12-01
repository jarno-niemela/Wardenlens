//! Adversarial tests for ticket #314: the `PullPoint` subscription loop through the public API
//! only. A loopback fake camera on 127.0.0.1 (a second one on 127.0.0.2 where a test needs
//! "another host"); injected wall and monotonic clocks; a paused `tokio` clock for the backoff
//! (TEST-5). Every `next()` runs under a virtual-time hang guard.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wardenlens_core::camera::{CameraId, Credential, Host};
use wardenlens_core::connection::JitterSource;
use wardenlens_core::events::{EventKind, SignalSource, SignalState, SourceError, SourceItem};
use wardenlens_core::time::{Clock, MonoMs, MonotonicClock, Timestamp};
use wardenlens_onvif::{AUTH_REFUSALS_LIMIT, ClientConfig, OnvifClient, PullPointSource};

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
const PASSWORD: &str = "adv314-secret-pw";

// ---- the fake camera ----

#[derive(Clone)]
enum Reply {
    Http(u16, String),
    Close,
}

#[derive(Default)]
struct Queues {
    create: VecDeque<Reply>,
    pull: VecDeque<Reply>,
    renew: VecDeque<Reply>,
}

struct Fake {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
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

async fn spawn_fake(ip: &str) -> Fake {
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let q = Arc::new(Mutex::new(Queues::default()));
    let (acc, reqs, qq) = (accepted.clone(), requests.clone(), q.clone());
    let port = addr.port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            acc.fetch_add(1, Ordering::SeqCst);
            let (reqs, qq) = (reqs.clone(), qq.clone());
            tokio::spawn(async move {
                let Some(request) = read_request(&mut stream).await else {
                    return;
                };
                let reply = {
                    let mut q = qq.lock().unwrap();
                    let queue = match kind_of(&request) {
                        "create" => &mut q.create,
                        "pull" => &mut q.pull,
                        _ => &mut q.renew,
                    };
                    queue.pop_front().unwrap_or(Reply::Close)
                };
                reqs.lock().unwrap().push(request);
                match reply {
                    Reply::Http(status, body) => {
                        let body = body.replace("@PORT@", &port.to_string());
                        let head = format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(body.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    }
                    Reply::Close => drop(stream),
                }
            });
        }
    });
    Fake {
        addr,
        accepted,
        requests,
        q,
    }
}

impl Fake {
    fn queue(&self, create: Vec<Reply>, pull: Vec<Reply>, renew: Vec<Reply>) {
        let mut q = self.q.lock().unwrap();
        q.create.extend(create);
        q.pull.extend(pull);
        q.renew.extend(renew);
    }

    fn actions(&self) -> Vec<&'static str> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| kind_of(r))
            .collect()
    }
}

// ---- SOAP bodies ----

const NS: &str = r#"xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tns1="http://www.onvif.org/ver10/topics""#;

fn env(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><env:Envelope {NS}><env:Body>{body}</env:Body></env:Envelope>"#
    )
}

fn ok(body: String) -> Reply {
    Reply::Http(200, body)
}

/// A creation answered with `address` and the camera's own `CurrentTime`/`TerminationTime`.
fn create_with_times(address: &str, current: &str, termination: &str) -> Reply {
    ok(env(&format!(
        "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>{address}</wsa:Address></tev:SubscriptionReference>\
         <wsnt:CurrentTime>{current}</wsnt:CurrentTime><wsnt:TerminationTime>{termination}</wsnt:TerminationTime></tev:CreatePullPointSubscriptionResponse>"
    )))
}

fn create_reply(address: &str) -> Reply {
    create_with_times(address, "2001-02-03T04:05:06Z", "2001-02-03T04:06:06Z")
}

fn create_good() -> Reply {
    create_reply("http://127.0.0.1:@PORT@/sub-1")
}

fn note_ns(topic: &str, extra_ns: &str, item: &str, value: &str) -> String {
    format!(
        "<wsnt:NotificationMessage><wsnt:Topic Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\"{extra_ns}>{topic}</wsnt:Topic>\
         <wsnt:Message><tt:Message UtcTime=\"2001-02-03T04:05:06Z\" PropertyOperation=\"Changed\"><tt:Source><tt:SimpleItem Name=\"Rule\" Value=\"r\"/></tt:Source>\
         <tt:Data><tt:SimpleItem Name=\"{item}\" Value=\"{value}\"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

fn motion(value: &str) -> String {
    note_ns(
        "tns1:RuleEngine/CellMotionDetector/Motion",
        "",
        "IsMotion",
        value,
    )
}

fn pull(notes: &[String]) -> Reply {
    ok(env(&format!(
        "<tev:PullMessagesResponse><tev:CurrentTime>2001-02-03T04:05:06Z</tev:CurrentTime><tev:TerminationTime>2001-02-03T04:06:06Z</tev:TerminationTime>{}</tev:PullMessagesResponse>",
        notes.concat()
    )))
}

fn renewed() -> Reply {
    ok(env(
        "<wsnt:RenewResponse><wsnt:TerminationTime>2001-02-03T04:06:06Z</wsnt:TerminationTime></wsnt:RenewResponse>",
    ))
}

fn unauthorized() -> Reply {
    Reply::Http(401, String::new())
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
    c.request_timeout = Duration::from_secs(5);
    c.body_timeout = Duration::from_secs(5);
    c
}

async fn rig() -> Rig {
    let fake = spawn_fake("127.0.0.1").await;
    let client = OnvifClient::new(
        Host::new("127.0.0.1").unwrap(),
        NonZeroU16::new(fake.addr.port()).unwrap(),
        Some(Credential::new("adv314", SecretString::from(PASSWORD))),
    )
    .with_config(fast());
    let wall = Arc::new(AtomicI64::new(WALL0));
    let mono = Arc::new(AtomicU64::new(MONO0));
    let src = PullPointSource::new(
        client,
        CameraId::new("cam-adv").unwrap(),
        Wall(wall),
        Mono(mono.clone()),
        Zero,
    );
    Rig { fake, mono, src }
}

impl Rig {
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        tokio::time::timeout(Duration::from_secs(3_600), self.src.next())
            .await
            .expect("next() hung")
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

// ---- renew before the termination the camera granted ----

/// ONVIF lets the device pick the termination time; the camera says so in the creation reply
/// (here: 10 s, not the 60 s asked for). The ticket's criterion is "renew is sent before
/// termination time", so 11 s after the creation a renew must precede the next pull.
#[tokio::test(start_paused = true)]
async fn a_shorter_termination_granted_by_the_camera_is_renewed_before_it_expires() {
    let mut r = rig().await;
    r.fake.queue(
        vec![create_with_times(
            "http://127.0.0.1:@PORT@/sub-1",
            "2001-02-03T04:05:06Z",
            "2001-02-03T04:05:16Z",
        )],
        vec![pull(&[motion("true")]), pull(&[motion("false")])],
        vec![renewed()],
    );
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    r.advance(4_000);
    assert!(is_signal(
        &r.item().await,
        EventKind::Motion,
        SignalState::Active
    ));
    // 11 s after the creation: the camera's subscription ended at 10 s.
    r.advance(7_000);
    let _ = r.item().await;
    let acts = r.fake.actions();
    assert_eq!(
        acts,
        ["create", "pull", "renew", "pull"],
        "the second pull went out after the camera's termination time without a renew"
    );
}

/// The renew reply also names the granted termination: a camera that grants 10 s at every
/// renewal must be renewed again before those 10 s run out.
#[tokio::test(start_paused = true)]
async fn a_short_termination_in_the_renew_reply_is_honoured() {
    let mut r = rig().await;
    let short_renew = ok(env(
        "<wsnt:RenewResponse><wsnt:TerminationTime>2001-02-03T04:05:46Z</wsnt:TerminationTime><wsnt:CurrentTime>2001-02-03T04:05:36Z</wsnt:CurrentTime></wsnt:RenewResponse>",
    ));
    r.fake.queue(
        vec![create_good()],
        vec![pull(&[motion("true")]), pull(&[motion("false")])],
        vec![short_renew, renewed()],
    );
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    r.advance(30_000);
    let _ = r.item().await; // renew (granted 10 s), then pull
    r.advance(11_000);
    let _ = r.item().await;
    assert_eq!(
        r.fake.actions(),
        ["create", "renew", "pull", "renew", "pull"],
        "pulled after the renewed termination without renewing"
    );
}

// ---- topic prefixes are QNames ----

/// The topic is a `QName`: the prefix is whatever the camera bound to the ONVIF topics namespace.
/// ADR 0007 section 7 names the topic `RuleEngine/CellMotionDetector/Motion`, not a prefix.
#[tokio::test(start_paused = true)]
async fn a_topic_with_another_prefix_for_the_onvif_topics_namespace_is_motion() {
    let mut r = rig().await;
    let n = note_ns(
        "tnsx:RuleEngine/CellMotionDetector/Motion",
        r#" xmlns:tnsx="http://www.onvif.org/ver10/topics""#,
        "IsMotion",
        "true",
    );
    r.fake
        .queue(vec![create_good()], vec![pull(&[n])], Vec::new());
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    let item = r.item().await;
    assert!(
        is_signal(&item, EventKind::Motion, SignalState::Active),
        "{item:?}; counters {:?}",
        r.src.counters()
    );
}

/// The converse: `tns1` bound to some other namespace is not the ONVIF topic set.
#[tokio::test(start_paused = true)]
async fn tns1_bound_to_a_foreign_namespace_is_not_an_onvif_topic() {
    let mut r = rig().await;
    let foreign = note_ns(
        "tns1:RuleEngine/CellMotionDetector/Motion",
        r#" xmlns:tns1="urn:example:not-onvif""#,
        "IsMotion",
        "true",
    );
    r.fake.queue(
        vec![create_good()],
        vec![pull(&[foreign, motion("false")])],
        Vec::new(),
    );
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    let item = r.item().await;
    assert!(
        is_signal(&item, EventKind::Motion, SignalState::Inactive),
        "the foreign-namespace topic was mapped: {item:?}"
    );
}

// ---- ordering: no signal lost behind a failure ----

#[tokio::test(start_paused = true)]
async fn signals_of_the_last_good_pull_come_before_lost() {
    let mut r = rig().await;
    r.fake.queue(
        vec![create_good(), create_good()],
        vec![
            pull(&[motion("true"), motion("false")]),
            Reply::Close,
            pull(&[motion("true")]),
        ],
        Vec::new(),
    );
    let mut seen = Vec::new();
    for _ in 0..6 {
        seen.push(r.item().await);
    }
    assert!(matches!(seen[0], SourceItem::Connected { .. }));
    assert!(is_signal(&seen[1], EventKind::Motion, SignalState::Active));
    assert!(is_signal(
        &seen[2],
        EventKind::Motion,
        SignalState::Inactive
    ));
    assert!(matches!(seen[3], SourceItem::Lost { .. }));
    assert!(matches!(seen[4], SourceItem::Connected { .. }));
    assert!(is_signal(&seen[5], EventKind::Motion, SignalState::Active));
}

// ---- credentials refused ----

/// The ADR: `Err` for a permanent failure, credentials refused. A camera that accepts the
/// creation but answers every pull with 401 refuses the credentials just as surely; it must not
/// flap `Connected`/`Lost` for ever.
#[tokio::test(start_paused = true)]
async fn pulls_refused_every_time_end_the_source() {
    let mut r = rig().await;
    let limit = usize::try_from(AUTH_REFUSALS_LIMIT).unwrap();
    // Far more cycles than the limit, so the fake never runs dry before the check below.
    let cycles = 10 * limit;
    r.fake.queue(
        (0..cycles).map(|_| create_good()).collect(),
        (0..cycles).map(|_| unauthorized()).collect(),
        Vec::new(),
    );
    // Each cycle is `Connected` then `Lost`; after `limit + 1` cycles the source must have ended.
    for _ in 0..2 * (limit + 1) {
        if r.next().await == Err(SourceError::CredentialsRefused) {
            return;
        }
    }
    panic!(
        "still Connected/Lost flapping after {} cycles of 401 pulls; actions {:?}",
        limit + 1,
        r.fake.actions()
    );
}

/// After the permanent error the source stays ended: no new request, the same error.
#[tokio::test(start_paused = true)]
async fn the_permanent_error_is_sticky_and_sends_nothing_more() {
    let mut r = rig().await;
    let n = usize::try_from(AUTH_REFUSALS_LIMIT).unwrap();
    r.fake.queue(
        (0..n + 5).map(|_| unauthorized()).collect(),
        Vec::new(),
        Vec::new(),
    );
    assert_eq!(r.next().await, Err(SourceError::CredentialsRefused));
    let before = r.fake.accepted.load(Ordering::SeqCst);
    assert_eq!(before, n);
    for _ in 0..3 {
        assert_eq!(r.next().await, Err(SourceError::CredentialsRefused));
    }
    assert_eq!(r.fake.accepted.load(Ordering::SeqCst), before);
}

// ---- SSRF: every spelling of another host ----

#[tokio::test(start_paused = true)]
async fn other_host_spellings_are_refused_and_reach_nothing() {
    let other = spawn_fake("127.0.0.2").await;
    let p = other.addr.port();
    let rows = [
        format!("http://127.0.0.2:{p}/x"),
        format!("HTTP://127.0.0.2:{p}/x"),
        format!("http://[::ffff:127.0.0.2]:{p}/x"),
        format!("http://[::1]:{p}/x"),
        format!("http://127.0.0.1%2e:{p}/x"),
        format!("http://127%2e0.0.2:{p}/x"),
        format!("http://0x7f.0.0.2:{p}/x"),
        format!("http://2130706434:{p}/x"),
        format!("http://127.1:{p}/x"),
        format!("http://xn--80ak6aa92e.com:{p}/x"),
        format!("http://\u{ff11}27.0.0.2:{p}/x"),
        format!("http://user:pw@127.0.0.2:{p}/x"),
        format!("http://127.0.0.2\\@127.0.0.1:{p}/x"),
        format!("http://127.0.0.1:{p}@127.0.0.2:{p}/x"),
        format!("http:/127.0.0.2:{p}/x"),
        format!("http:127.0.0.2:{p}/x"),
        format!("//127.0.0.2:{p}/x"),
        format!("http://127.0.0.2:{p}/x?u=http://127.0.0.1"),
        format!("  http://127.0.0.2:{p}/x"),
    ];
    for row in &rows {
        let mut r = rig().await;
        r.fake.queue(
            vec![create_reply(row), create_good()],
            vec![pull(&[motion("true")])],
            Vec::new(),
        );
        assert!(
            matches!(r.item().await, SourceItem::Connected { .. }),
            "{row}"
        );
        assert_eq!(r.src.counters().refused_addresses, 1, "{row}");
        assert_eq!(r.fake.actions(), ["create", "create"], "{row}");
    }
    assert_eq!(other.accepted.load(Ordering::SeqCst), 0);
}

/// A 3xx answer to a pull is never followed, and no request reaches the `Location`.
#[tokio::test(start_paused = true)]
async fn a_redirect_is_not_followed() {
    let other = spawn_fake("127.0.0.2").await;
    let mut r = rig().await;
    let loc = format!("http://127.0.0.2:{}/sub-evil", other.addr.port());
    let redirect = Reply::Http(307, format!("<a href=\"{loc}\"/>"));
    r.fake.queue(
        vec![create_good(), create_good()],
        vec![redirect, pull(&[motion("true")])],
        Vec::new(),
    );
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    assert!(matches!(r.item().await, SourceItem::Lost { .. }));
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    assert!(is_signal(
        &r.item().await,
        EventKind::Motion,
        SignalState::Active
    ));
    assert_eq!(other.accepted.load(Ordering::SeqCst), 0);
}

/// The password reaches neither the wire nor `Debug`.
#[tokio::test(start_paused = true)]
async fn the_password_never_appears_on_the_wire_or_in_debug() {
    let mut r = rig().await;
    r.fake.queue(
        vec![create_good()],
        vec![pull(&[motion("true")]), pull(&[motion("false")])],
        vec![renewed()],
    );
    r.item().await;
    r.item().await;
    r.advance(30_000);
    r.item().await;
    for req in r.fake.requests.lock().unwrap().iter() {
        assert!(!req.contains(PASSWORD));
        assert!(!req.contains("adv314-secret"));
    }
    let dbg = format!("{:?}", r.src);
    assert!(!dbg.contains(PASSWORD) && !dbg.contains("adv314") && !dbg.contains("127.0.0.1"));
}

// ---- no busy loop while down ----

/// While the camera is down, each attempt waits a backoff of virtual time: 50 failed creations
/// take at least the policy's minimum delay each.
#[tokio::test(start_paused = true)]
async fn a_dead_camera_is_retried_with_a_wait_not_in_a_spin() {
    let mut r = rig().await;
    r.fake.queue(
        (0..40)
            .map(|_| Reply::Close)
            .chain([create_good()])
            .collect(),
        Vec::new(),
        Vec::new(),
    );
    let start = tokio::time::Instant::now();
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    assert_eq!(r.fake.accepted.load(Ordering::SeqCst), 41);
    // Backoff::DEFAULT starts at 2 s; 40 waits are at least 40 s of virtual time.
    assert!(
        start.elapsed() >= Duration::from_secs(40),
        "{:?}",
        start.elapsed()
    );
}
