//! The supervised vendor sources (Baichuan here, Dahua in [`dahua`]) against an in-memory camera, on tokio's paused clock: no test
//! waits for real time, and `advance` is the only thing that moves it.

use std::future::Future;
use std::num::NonZeroU16;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use secrecy::SecretString;
use tokio::io::{DuplexStream, duplex};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use wardenlens_core::camera::{Credential, CredentialSource, Host};
use wardenlens_core::config::bind::BindClass;
use wardenlens_core::events::SignalState;
use wardenlens_core::mode::{ApprovedAddr, Connector, EgressError, EgressRequest, Mode};
use wardenlens_core::time::{Clock, Timestamp};
use wardenlens_ingest::InstantClock;

use wardenlens_baichuan::Target;

use self::both::VENDORS;
use super::super::tests::settle;
use super::*;
use crate::test_support::baichuan_peer::{AES, Peer, XOR};
use crate::test_support::{ThreadLog, guarded};

mod adv_783;
mod adv_784;
mod adv_784_r2;
mod both;
mod dahua;
mod denial;
mod held;
mod siblings;

const HOST: &str = "192.0.2.77";
const USER: &str = "user-7Qx";
const PASSWORD: &str = "pass-7Qx";

#[derive(Clone)]
struct Net {
    /// Connections opened.
    dials: Arc<AtomicUsize>,
    /// Connections asked for, the denied ones included.
    requests: Arc<AtomicUsize>,
    denies: Arc<AtomicBool>,
    /// While set, no connection can be made.
    down: Arc<AtomicBool>,
    /// While set, asking for a connection panics.
    panics: Arc<AtomicBool>,
    cameras: mpsc::UnboundedSender<DuplexStream>,
}

impl Connector for Net {
    type Stream = DuplexStream;

    fn connect(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<DuplexStream, EgressError>> + Send {
        self.requests.fetch_add(1, Ordering::SeqCst);
        assert!(!self.panics.load(Ordering::SeqCst), "synthetic panic");
        if self.denies.load(Ordering::SeqCst) {
            return std::future::ready(Err(EgressError::DeniedAddress {
                mode: Mode::Privacy,
                purpose: request.purpose,
                class: BindClass::Public,
            }));
        }
        if self.down.load(Ordering::SeqCst) {
            return std::future::ready(Err(EgressError::Unreachable {
                mode: Mode::Privacy,
                purpose: request.purpose,
            }));
        }
        self.dials.fetch_add(1, Ordering::SeqCst);
        let (ours, theirs) = duplex(64 * 1024);
        self.cameras.send(theirs).unwrap();
        std::future::ready(Ok(ours))
    }

    fn approve(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<ApprovedAddr, EgressError>> + Send {
        std::future::ready(Err(EgressError::Unreachable {
            mode: Mode::Privacy,
            purpose: request.purpose,
        }))
    }
}

#[derive(Clone)]
struct Stored {
    login: Arc<Mutex<Option<(String, String)>>>,
    /// How often it was asked: once per connection attempt.
    reads: Arc<AtomicUsize>,
    /// How long it takes to answer.
    takes: Arc<Mutex<Duration>>,
    /// Called each time it is asked.
    asked: Arc<Mutex<Option<Hook>>>,
}

type Hook = Box<dyn Fn() + Send>;

impl CredentialSource for Stored {
    type Error = std::convert::Infallible;

    fn credential(
        &self,
        _: &CameraId,
    ) -> impl Future<Output = Result<Option<Credential>, Self::Error>> + Send {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(asked) = &*self.asked.lock().unwrap() {
            asked();
        }
        let login = self.login.lock().unwrap().clone();
        let takes = *self.takes.lock().unwrap();
        async move {
            if !takes.is_zero() {
                tokio::time::sleep(takes).await;
            }
            Ok(login.map(|(u, p)| Credential::new(u, SecretString::from(p))))
        }
    }
}

#[derive(Clone)]
struct Wall;

impl Clock for Wall {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }
}

type Yielded = Result<SourceItem, SourceError>;

/// The source in a task of its own, as the pump runs it.
struct Rig {
    dials: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    denies: Arc<AtomicBool>,
    down: Arc<AtomicBool>,
    panics: Arc<AtomicBool>,
    stored: Stored,
    cameras: mpsc::UnboundedReceiver<DuplexStream>,
    items: mpsc::UnboundedReceiver<Yielded>,
    stop: wardenlens_ingest::CancelToken,
    task: JoinHandle<()>,
}

fn baichuan(camera: &str) -> Target {
    Target {
        camera: CameraId::new(camera).unwrap(),
        host: Host::new(HOST).unwrap(),
        port: NonZeroU16::new(9000).unwrap(),
        channel: 0,
    }
}

type RigRecipe<T, K = Stored> = Recipe<T, Net, K, Wall, InstantClock>;

/// The source of `camera`, its connector and its login chosen by the test, alone on its host.
fn source<T, K>(camera: &str, target: T, net: Net, credentials: K) -> VendorEvents<RigRecipe<T, K>>
where
    RigRecipe<T, K>: Build,
{
    source_at(&own_guard(), camera, target, net, credentials)
}

/// The guard of a host with one source.
fn own_guard() -> Arc<Guard> {
    Hosts::new(FingerprintKey::random().unwrap()).guard(&Host::new(HOST).unwrap(), NonZeroU16::MIN)
}

/// As [`source`], sharing the host of `guard`.
fn source_at<T, K>(
    guard: &Arc<Guard>,
    camera: &str,
    target: T,
    net: Net,
    credentials: K,
) -> VendorEvents<RigRecipe<T, K>>
where
    RigRecipe<T, K>: Build,
{
    VendorEvents::new(Parts {
        camera: CameraId::new(camera).unwrap(),
        target,
        connector: net,
        credentials,
        guard: Arc::clone(guard),
        wall: Wall,
        mono: InstantClock::new(),
        seed: 1,
    })
}

/// A connector, and the cameras' ends of what it connects.
fn net(denies: bool) -> (Net, mpsc::UnboundedReceiver<DuplexStream>) {
    let (cameras, theirs) = mpsc::unbounded_channel();
    let net = Net {
        dials: Arc::default(),
        requests: Arc::default(),
        denies: Arc::new(AtomicBool::new(denies)),
        down: Arc::default(),
        panics: Arc::default(),
        cameras,
    };
    (net, theirs)
}

fn rig(denies: bool) -> Rig {
    rig_of(denies, baichuan("cam-a"))
}

fn rig_of<T>(denies: bool, target: T) -> Rig
where
    T: Send + Sync + 'static,
    RigRecipe<T>: Build,
    <RigRecipe<T> as Build>::Driver: Sync + 'static,
{
    rig_at(&own_guard(), "cam-a", denies, target)
}

fn rig_at<T>(guard: &Arc<Guard>, camera: &str, denies: bool, target: T) -> Rig
where
    T: Send + Sync + 'static,
    RigRecipe<T>: Build,
    <RigRecipe<T> as Build>::Driver: Sync + 'static,
{
    let (net, cameras) = net(denies);
    let (dials, requests) = (Arc::clone(&net.dials), Arc::clone(&net.requests));
    let (denies, down) = (Arc::clone(&net.denies), Arc::clone(&net.down));
    let panics = Arc::clone(&net.panics);
    let stored = Stored {
        login: Arc::new(Mutex::new(Some((USER.to_owned(), PASSWORD.to_owned())))),
        reads: Arc::default(),
        takes: Arc::default(),
        asked: Arc::default(),
    };
    let mut source = source_at(guard, camera, target, net, stored.clone());
    let (sent, items) = mpsc::unbounded_channel();
    let stop = wardenlens_ingest::CancelToken::new();
    let stopped = stop.clone();
    let task = tokio::spawn(async move {
        loop {
            let item = tokio::select! {
                biased;
                () = stopped.cancelled() => break,
                item = source.next() => item,
            };
            let ended = item.is_err();
            sent.send(item).unwrap();
            if ended {
                break;
            }
        }
        source.close().await;
    });
    Rig {
        dials,
        requests,
        denies,
        down,
        panics,
        stored,
        cameras,
        items,
        stop,
        task,
    }
}

impl Rig {
    fn dials(&self) -> usize {
        self.dials.load(Ordering::SeqCst)
    }

    fn reads(&self) -> usize {
        self.stored.reads.load(Ordering::SeqCst)
    }

    fn store(&self, user: &str, password: &str) {
        *self.stored.login.lock().unwrap() = Some((user.to_owned(), password.to_owned()));
    }

    async fn camera(&mut self, level: u8, password: &str) -> Peer<DuplexStream> {
        Peer::new(self.cameras.recv().await.unwrap(), level, password)
    }

    /// Ten reconnect ticks: the longest retry delay is 30 s, so each step holds at least one
    /// attempt, which reads the credential.
    async fn ten_ticks(&self) {
        settle().await;
        for _ in 0..10 {
            let before = self.reads();
            tokio::time::advance(Duration::from_secs(30)).await;
            settle().await;
            assert!(self.reads() > before, "an attempt was due");
        }
    }
}

async fn refused(rig: &mut Rig, user: &str, password: &str) {
    let mut camera = rig.camera(AES, password).await;
    let login = camera.login_of(user, password).await;
    camera.refuse(login).await;
    assert!(camera.read().await.is_none(), "the source hangs up");
}

/// Acceptance: after a refusal ten reconnect ticks with the same credential open no connection;
/// a changed one (the user, or the password, alone) is tried once, and when that is refused too
/// it is held back in turn.
#[test]
fn a_refused_credential_opens_no_connection_until_it_changes_and_then_one() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let mut dials = 0;
        for (user, password) in [
            (USER, PASSWORD),
            (USER, "pass-changed"),
            ("user-changed", "pass-changed"),
        ] {
            rig.store(user, password);
            refused(&mut rig, user, password).await;
            dials += 1;
            assert_eq!(rig.dials(), dials, "tried once");
            rig.ten_ticks().await;
            assert_eq!(rig.dials(), dials, "ten ticks, no connection");
            assert_eq!(
                log.matching(&["ERROR", "camera=cam-a", "refused the login"])
                    .len(),
                dials
            );
        }
        // Without a credential, and with the refused one back: still none.
        *rig.stored.login.lock().unwrap() = None;
        rig.ten_ticks().await;
        rig.store("user-changed", "pass-changed");
        rig.ten_ticks().await;
        assert_eq!(rig.dials(), dials);
        assert!(rig.items.try_recv().is_err(), "nothing was yielded");
        assert!(
            log.matching(&["did not answer"]).is_empty(),
            "a refusal is an answer: {}",
            log.text()
        );
        for secret in [HOST, "user-", "pass-"] {
            assert!(!log.text().contains(secret), "{secret}: {}", log.text());
        }
    });
}

/// A refused credential that comes back is not sent again while no other one was accepted: not
/// after one that was stored but never reached the camera, and not after one that was refused too.
#[test]
fn a_refused_credential_that_comes_back_opens_no_connection() {
    for (vendor, tried) in VENDORS.into_iter().flat_map(|v| [(v, false), (v, true)]) {
        guarded(true, move || async move {
            let mut rig = vendor.rig(false);
            vendor.login(&mut rig, PASSWORD).await.refuse().await;
            rig.down.store(!tried, Ordering::SeqCst);
            rig.store(USER, "pass-2");
            if tried {
                vendor.login(&mut rig, "pass-2").await.refuse().await;
            } else {
                rig.ten_ticks().await;
            }
            rig.down.store(false, Ordering::SeqCst);
            let dials = 1 + usize::from(tried);
            assert_eq!(rig.dials(), dials, "{vendor:?}, tried: {tried}");
            rig.store(USER, PASSWORD);
            rig.ten_ticks().await;
            assert_eq!(rig.dials(), dials, "{vendor:?}, tried: {tried}");
        });
    }
}

/// Once the camera has accepted another credential the first one may be tried again, once.
#[test]
fn an_accepted_credential_ends_the_earlier_refusals() {
    guarded(true, || async {
        for vendor in VENDORS {
            let mut rig = vendor.rig(false);
            vendor.login(&mut rig, PASSWORD).await.refuse().await;
            rig.store(USER, "pass-2");
            let mut camera = vendor.login(&mut rig, "pass-2").await;
            camera.accept().await;
            rig.items.recv().await.unwrap().unwrap();
            rig.store(USER, PASSWORD);
            drop(camera);
            vendor.login(&mut rig, PASSWORD).await.refuse().await;
            rig.ten_ticks().await;
            assert_eq!(rig.dials(), 3, "{vendor:?}");
        }
    });
}

/// A changed credential that the camera accepts brings the events back without a restart.
#[test]
fn a_changed_credential_that_is_accepted_brings_the_events_back() {
    guarded(true, || async {
        let mut rig = rig(false);
        refused(&mut rig, USER, PASSWORD).await;
        rig.store(USER, "pass-2");
        let mut camera = rig.camera(AES, "pass-2").await;
        let login = camera.login_of(USER, "pass-2").await;
        camera.accept(login).await;
        assert!(matches!(
            rig.items.recv().await,
            Some(Ok(SourceItem::Connected { .. }))
        ));
        camera.motion(true).await;
        let Some(Ok(SourceItem::Signal(signal))) = rig.items.recv().await else {
            panic!("a signal");
        };
        assert_eq!(signal.state, SignalState::Active);
        assert_eq!(rig.dials(), 2);
    });
}

/// A camera that hangs up without an answer: one warning per login that was sent, at the time of
/// its failure and not only when something is yielded, and the third says that the next one
/// waits. A login that is accepted starts the count again.
#[test]
fn each_unconfirmed_login_is_warned_about_once() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let warned = |log: &ThreadLog, n: usize| {
            log.matching(&[
                "WARN",
                "camera=cam-a",
                &format!("unconfirmed_logins={n} "),
                "did not answer",
            ])
            .len()
        };
        for n in 1..=4 {
            let mut camera = rig.camera(AES, PASSWORD).await;
            camera.login_of(USER, PASSWORD).await;
            drop(camera);
            settle().await;
            assert_eq!(rig.dials(), n);
            assert_eq!(warned(&log, n), 1, "{n}: {}", log.text());
            let slowed = log.matching(&["WARN", "camera=cam-a", "waits 15 minutes"]);
            assert_eq!(slowed.len(), n.saturating_sub(2), "{n}: {}", log.text());
            if n == 3 {
                // The waiting source reads nothing, dials nothing and logs nothing.
                let (reads, lines) = (rig.reads(), log.text());
                tokio::time::advance(Duration::from_mins(14)).await;
                settle().await;
                assert_eq!((rig.reads(), log.text()), (reads, lines));
            }
        }
        let mut camera = rig.camera(AES, PASSWORD).await;
        let login = camera.login_of(USER, PASSWORD).await;
        camera.accept(login).await;
        rig.items.recv().await.unwrap().unwrap();
        drop(camera);
        assert!(matches!(
            rig.items.recv().await,
            Some(Ok(SourceItem::Lost { .. }))
        ));
        let mut camera = rig.camera(AES, PASSWORD).await;
        camera.login_of(USER, PASSWORD).await;
        drop(camera);
        settle().await;
        assert_eq!(log.matching(&["WARN", "unconfirmed_logins=1 "]).len(), 2);
        assert_eq!(log.matching(&["WARN"]).len(), 5, "{}", log.text());
    });
}

/// A failure before the login was sent changes no count, so it adds no line.
#[test]
fn a_failure_without_a_login_is_not_another_unconfirmed_one() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let mut camera = rig.camera(AES, PASSWORD).await;
        camera.login_of(USER, PASSWORD).await;
        drop(camera);
        for _ in 0..3 {
            drop(rig.cameras.recv().await.unwrap());
        }
        settle().await;
        assert_eq!(rig.dials(), 4);
        assert_eq!(log.matching(&["WARN"]).len(), 1, "{}", log.text());
    });
}

/// The counts of the driver that replaces a refused one start at zero, and so does the log: its
/// first downgraded login is logged although the old driver had logged one too.
#[test]
fn the_log_starts_over_with_the_next_driver() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let mut camera = rig.camera(XOR, PASSWORD).await;
        let login = camera.login_of(USER, PASSWORD).await;
        // Changed before the refusal arrives, so the very next attempt logs in.
        rig.store(USER, "pass-2");
        camera.refuse(login).await;
        let mut camera = rig.camera(XOR, "pass-2").await;
        let login = camera.login_of(USER, "pass-2").await;
        camera.accept(login).await;
        rig.items.recv().await.unwrap().unwrap();
        assert_eq!(log.matching(&["DEBUG", "below AES"]).len(), 2);
    });
}

/// Each login below AES is one debug line, and never a warning.
#[test]
fn a_downgraded_login_is_a_debug_line() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        for n in 1..=2 {
            let mut camera = rig.camera(XOR, PASSWORD).await;
            let login = camera.login_of(USER, PASSWORD).await;
            camera.accept(login).await;
            rig.items.recv().await.unwrap().unwrap();
            camera.motion(true).await;
            rig.items.recv().await.unwrap().unwrap();
            assert_eq!(
                log.matching(&["DEBUG", "camera=cam-a", "below AES"]).len(),
                n
            );
            drop(camera);
            rig.items.recv().await.unwrap().unwrap();
        }
        let mut camera = rig.camera(AES, PASSWORD).await;
        let login = camera.login_of(USER, PASSWORD).await;
        camera.accept(login).await;
        rig.items.recv().await.unwrap().unwrap();
        assert_eq!(log.matching(&["below AES"]).len(), 2);
        assert!(log.matching(&["WARN"]).is_empty(), "{}", log.text());
    });
}

/// `close` sends message 2 (note 7.7) and hangs up, and a camera that never reads it holds the
/// stop for the driver's bound of two seconds, not longer.
#[test]
fn close_logs_out_within_its_bound() {
    guarded(true, || async {
        let mut rig = rig(false);
        let mut camera = rig.camera(AES, PASSWORD).await;
        let login = camera.login_of(USER, PASSWORD).await;
        camera.accept(login).await;
        rig.items.recv().await.unwrap().unwrap();
        let at = tokio::time::Instant::now();
        rig.stop.cancel();
        rig.task.await.unwrap();
        assert!(at.elapsed() <= Duration::from_secs(2), "{:?}", at.elapsed());
        let (request, body) = camera.read().await.unwrap();
        assert_eq!(request.id, 2, "a logout");
        assert!(!body.contains(USER) && !body.contains(PASSWORD));
        assert!(camera.read().await.is_none(), "and a close");
    });
}
