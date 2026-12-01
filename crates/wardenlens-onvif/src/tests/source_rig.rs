//! The shared rig of the `PullPoint` source tests (task #314). Time: the injected wall and
//! monotonic clocks are plain atomics the test moves; the backoff wait is a paused `tokio` clock,
//! so no test sleeps (TEST-5).
//!
//! Hang guard (TEST-5 (a)): [`paused`] runs a test on its own thread with its own paused
//! current-thread runtime, and the test thread waits for it with `recv_timeout(30 s)` of real
//! time. A source that spins without yielding never lets virtual time advance, so a guard inside
//! the runtime could not fire; the guard outside can. The hung thread is left behind (it ends with
//! the process) and the test fails. Inside, every `next()` also has a 600 s virtual-time guard
//! that catches a loop which does yield (a retry that never succeeds).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wardenlens_core::camera::{CameraId, Credential};
use wardenlens_core::catalogue::EventSource;
use wardenlens_core::connection::{ConnectionState, JitterSource};
use wardenlens_core::events::{
    Arrival, EventKind, RawSignal, SignalSource, SignalState, SourceError, SourceItem,
};
use wardenlens_core::time::{Clock, MonoMs, MonotonicClock, Timestamp, UnixMs};

use super::client::{client, cred, fast};
use super::server::{Fake, Reply, Script, ok, spawn_scripted};
use crate::{OnvifClient, PullPointSource};

// ---- clocks and jitter ----

#[derive(Clone)]
pub(super) struct Wall(pub(super) Arc<AtomicI64>);
impl Clock for Wall {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Clone)]
pub(super) struct Mono(pub(super) Arc<AtomicU64>);
impl MonotonicClock for Mono {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.load(Ordering::SeqCst))
    }
}

pub(super) struct Zero;
impl JitterSource for Zero {
    fn next_u64(&mut self) -> u64 {
        0
    }
}

pub(super) const WALL0: i64 = 1_700_000_000_000;
pub(super) const MONO0: u64 = 1_000;

// ---- the scripted fake camera ----

#[derive(Default)]
pub(super) struct Queues {
    pub(super) create: VecDeque<Reply>,
    pub(super) pull: VecDeque<Reply>,
    pub(super) renew: VecDeque<Reply>,
    pub(super) pulls_seen: usize,
    pub(super) renews_seen: usize,
}

/// Called for each pull (`"pull"`) and renew (`"renew"`) request with the count of that kind so
/// far, before the reply is sent.
pub(super) type Hook = Box<dyn Fn(&str, usize) + Send + Sync>;

/// A reply is "Close" when its queue is empty, so a test that over-reads fails loudly.
pub(super) fn script(q: Arc<Mutex<Queues>>, port: Arc<AtomicU16>, hook: Option<Hook>) -> Script {
    Arc::new(move |req: &str| {
        let mut q = q.lock().expect("queues");
        let queue = if req.contains("/CreatePullPointSubscriptionRequest\"") {
            &mut q.create
        } else if req.contains("/PullMessagesRequest\"") {
            &mut q.pull
        } else {
            &mut q.renew
        };
        let reply = queue.pop_front().unwrap_or(Reply::Close);
        if req.contains("/PullMessagesRequest\"") {
            q.pulls_seen += 1;
            if let Some(h) = &hook {
                h("pull", q.pulls_seen);
            }
        } else if req.contains("/RenewRequest\"") {
            q.renews_seen += 1;
            if let Some(h) = &hook {
                h("renew", q.renews_seen);
            }
        }
        match reply {
            Reply::Http { status, body } => {
                let text = String::from_utf8_lossy(&body)
                    .replace("@PORT@", &port.load(Ordering::SeqCst).to_string());
                Reply::Http {
                    status,
                    body: text.into_bytes(),
                }
            }
            other => other,
        }
    })
}

pub(super) const NS: &str = r#"xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tns1="http://www.onvif.org/ver10/topics""#;

pub(super) fn env(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><env:Envelope {NS}><env:Body>{body}</env:Body></env:Envelope>"#
    )
}

pub(super) fn create_reply(address: &str) -> Reply {
    ok(&env(&format!(
        "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>{address}</wsa:Address></tev:SubscriptionReference></tev:CreatePullPointSubscriptionResponse>"
    )))
}

/// A creation answered with an address on the fake itself (`@PORT@` is its own port).
/// A creation answered with the camera's own `CurrentTime` and `TerminationTime` elements.
pub(super) fn create_with_times(current: &str, termination: &str) -> Reply {
    ok(&env(&format!(
        "<tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>http://127.0.0.1:@PORT@/sub-1?Idx=3</wsa:Address></tev:SubscriptionReference>\
         <wsnt:CurrentTime>{current}</wsnt:CurrentTime><wsnt:TerminationTime>{termination}</wsnt:TerminationTime></tev:CreatePullPointSubscriptionResponse>"
    )))
}

pub(super) fn create_good() -> Reply {
    create_reply("http://127.0.0.1:@PORT@/sub-1?Idx=3")
}

pub(super) fn note(topic: &str, op: Option<&str>, item: &str, value: &str) -> String {
    let op = op.map_or_else(String::new, |o| format!(" PropertyOperation=\"{o}\""));
    format!(
        "<wsnt:NotificationMessage><wsnt:Topic Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\">{topic}</wsnt:Topic>\
         <wsnt:Message><tt:Message UtcTime=\"2001-02-03T04:05:06Z\"{op}><tt:Source><tt:SimpleItem Name=\"Rule\" Value=\"r\"/></tt:Source>\
         <tt:Data><tt:SimpleItem Name=\"{item}\" Value=\"{value}\"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>"
    )
}

pub(super) const MOTION: &str = "tns1:RuleEngine/CellMotionDetector/Motion";

pub(super) fn motion(value: &str) -> String {
    note(MOTION, Some("Changed"), "IsMotion", value)
}

pub(super) fn pull(notes: &[String]) -> Reply {
    ok(&env(&format!(
        "<tev:PullMessagesResponse><tev:CurrentTime>2001-02-03T04:05:06Z</tev:CurrentTime><tev:TerminationTime>2001-02-03T04:06:06Z</tev:TerminationTime>{}</tev:PullMessagesResponse>",
        notes.concat()
    )))
}

impl Reply {
    pub(super) fn body(self) -> Vec<u8> {
        match self {
            Reply::Http { body, .. } => body,
            _ => Vec::new(),
        }
    }
}

pub(super) fn renewed() -> Reply {
    ok(&env(
        "<wsnt:RenewResponse><wsnt:TerminationTime>2001-02-03T04:06:06Z</wsnt:TerminationTime></wsnt:RenewResponse>",
    ))
}

// ---- the rig ----

/// Runs `test` on a fresh paused current-thread runtime on its own thread, failing it when it has
/// not finished after 30 s of real time. A panic in `test` is re-raised here.
pub(super) fn paused<F>(test: F)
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
        Err(e) => panic!("the test did not finish in 30 s (a hang or a busy loop): {e}"),
    }
}

pub(super) struct Rig {
    pub(super) fake: Fake,
    pub(super) q: Arc<Mutex<Queues>>,
    pub(super) wall: Arc<AtomicI64>,
    pub(super) mono: Arc<AtomicU64>,
    pub(super) src: PullPointSource<Wall, Mono, Zero>,
}

pub(super) fn cam() -> CameraId {
    CameraId::new("cam-a").expect("id")
}

pub(super) async fn rig_with(
    credential: Option<Credential>,
    hook: impl FnOnce(&Arc<AtomicI64>, &Arc<AtomicU64>) -> Option<Hook>,
    tune: impl FnOnce(OnvifClient) -> OnvifClient,
) -> Rig {
    let q = Arc::new(Mutex::new(Queues::default()));
    let port = Arc::new(AtomicU16::new(0));
    let wall = Arc::new(AtomicI64::new(WALL0));
    let mono = Arc::new(AtomicU64::new(MONO0));
    let fake = spawn_scripted(
        "127.0.0.1",
        script(q.clone(), port.clone(), hook(&wall, &mono)),
    )
    .await;
    port.store(fake.port(), Ordering::SeqCst);
    let c = tune(client(&fake, credential, fast()));
    let src = PullPointSource::new(c, cam(), Wall(wall.clone()), Mono(mono.clone()), Zero);
    Rig {
        fake,
        q,
        wall,
        mono,
        src,
    }
}

pub(super) async fn rig() -> Rig {
    rig_with(Some(cred()), |_, _| None, |c| c).await
}

impl Rig {
    pub(super) fn queue(&self, create: Vec<Reply>, pull: Vec<Reply>, renew: Vec<Reply>) {
        let mut q = self.q.lock().expect("queues");
        q.create.extend(create);
        q.pull.extend(pull);
        q.renew.extend(renew);
    }

    pub(super) async fn next(&mut self) -> Result<SourceItem, SourceError> {
        tokio::time::timeout(Duration::from_secs(600), self.src.next())
            .await
            .expect("next() hung")
    }

    pub(super) async fn item(&mut self) -> SourceItem {
        self.next().await.expect("an item")
    }

    pub(super) fn set(&self, wall: i64, mono: u64) {
        self.wall.store(wall, Ordering::SeqCst);
        self.mono.store(mono, Ordering::SeqCst);
    }

    /// `create`, `pull` or `renew` for every request the fake read, in order.
    pub(super) fn actions(&self) -> Vec<&'static str> {
        actions_of(&self.fake)
    }
}

pub(super) fn actions_of(fake: &Fake) -> Vec<&'static str> {
    fake.requests
        .lock()
        .expect("requests")
        .iter()
        .map(|r| {
            if r.contains("/CreatePullPointSubscriptionRequest\"") {
                "create"
            } else if r.contains("/PullMessagesRequest\"") {
                "pull"
            } else if r.contains("/RenewRequest\"") {
                "renew"
            } else {
                "other"
            }
        })
        .collect()
}

pub(super) fn at(wall: i64, mono: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(wall).expect("wall"),
        mono: MonoMs::from_millis(mono),
    }
}

pub(super) fn signal(kind: EventKind, state: SignalState, a: Arrival) -> SourceItem {
    SourceItem::Signal(RawSignal::new(cam(), kind, EventSource::Onvif, state, a))
}

pub(super) fn connected(a: Arrival) -> SourceItem {
    SourceItem::Connected {
        camera: cam(),
        source: EventSource::Onvif,
        at: a,
    }
}

pub(super) fn lost(a: Arrival) -> SourceItem {
    SourceItem::Lost {
        camera: cam(),
        source: EventSource::Onvif,
        at: a,
    }
}

pub(super) fn is_streaming(s: ConnectionState) -> bool {
    matches!(s, ConnectionState::Streaming { .. })
}
