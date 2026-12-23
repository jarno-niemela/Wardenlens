//! A denied connection is tried again (#784), for both vendors: when, how often, and what it does
//! not undo (a refused login, the spacing of logins without an answer).

use std::io;
use std::net::{IpAddr, TcpListener};

use tokio::net::TcpStream;
use tokio::time::Instant;
use wardenlens_egress::{Resolver, TokioConnector};

use super::*;
use crate::test_support::cgi_peer;

const PERIOD: Duration = Duration::from_mins(15);
/// One second less.
const ALMOST: Duration = Duration::from_secs(15 * 60 - 1);

#[derive(Debug, Clone, Copy)]
enum Vendor {
    Baichuan,
    Dahua,
}

const VENDORS: [Vendor; 2] = [Vendor::Baichuan, Vendor::Dahua];

/// A camera that has read a login and not answered it.
enum Asked<S> {
    Baichuan(Peer<S>, crate::test_support::baichuan_peer::Request),
    Dahua(cgi_peer::Peer<S>),
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> Asked<S> {
    async fn accept(&mut self) {
        match self {
            Self::Baichuan(peer, login) => peer.accept(*login).await,
            Self::Dahua(peer) => peer.accept().await,
        }
    }

    async fn refuse(mut self) {
        match &mut self {
            Self::Baichuan(peer, login) => {
                peer.refuse(*login).await;
                assert!(peer.read().await.is_none(), "the source hangs up");
            }
            Self::Dahua(peer) => {
                peer.refuse().await;
                assert!(peer.read().await.is_none(), "the source hangs up");
            }
        }
    }
}

impl Vendor {
    fn rig(self, denies: bool) -> Rig {
        match self {
            Self::Baichuan => rig(denies),
            Self::Dahua => dahua::rig(denies),
        }
    }

    async fn first_login<S>(self, wire: S, password: &str) -> Option<Asked<S>>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        match self {
            Self::Baichuan => {
                let mut peer = Peer::new(wire, AES, password);
                let login = peer.login_of(USER, password).await;
                Some(Asked::Baichuan(peer, login))
            }
            Self::Dahua => {
                let mut peer = cgi_peer::Peer::new(wire);
                peer.ask_for_digest().await;
                let logs_in = peer.login_or_close(USER, password).await;
                logs_in.then_some(Asked::Dahua(peer))
            }
        }
    }

    /// The next login of the source. The Dahua driver sends it on a second connection once one
    /// got no answer.
    async fn login(self, rig: &mut Rig, password: &str) -> Asked<DuplexStream> {
        let wire = rig.cameras.recv().await.unwrap();
        if let Some(asked) = self.first_login(wire, password).await {
            return asked;
        }
        let mut peer = cgi_peer::Peer::new(rig.cameras.recv().await.unwrap());
        peer.read_login_of(USER, password).await;
        Asked::Dahua(peer)
    }
}

impl Rig {
    /// Stops the source, so that it logs nothing into the next round of a test.
    async fn end(self) {
        self.stop.cancel();
        self.task.await.unwrap();
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    fn deny(&self, denies: bool) {
        self.denies.store(denies, Ordering::SeqCst);
    }

    /// The next attempt is denied, and the ones after it are not.
    async fn one_denial(&self) {
        self.deny(true);
        let before = self.requests();
        for _ in 0..PERIOD.as_secs().saturating_mul(2) {
            if self.requests() > before {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert!(self.requests() > before, "an attempt was due");
        self.deny(false);
    }

    async fn connected(&mut self) {
        let item = self.items.recv().await;
        assert!(
            matches!(item, Some(Ok(SourceItem::Connected { .. }))),
            "{item:?}"
        );
    }
}

fn denials(log: &ThreadLog) -> usize {
    log.matching(&["WARN", "camera=cam-a", "event source is denied"])
        .len()
}

/// A denied source is tried again 15 minutes later, not earlier, for as long as it is denied; the
/// log says it once; and a stop does not wait for the next try.
#[test]
fn a_denied_source_is_tried_again_every_fifteen_minutes() {
    guarded(true, || async {
        for vendor in VENDORS {
            let log = ThreadLog::start();
            let mut rig = vendor.rig(true);
            settle().await;
            for n in 1..=10 {
                assert_eq!(rig.requests(), n, "{vendor:?}");
                tokio::time::advance(ALMOST).await;
                settle().await;
                assert_eq!(rig.requests(), n, "{vendor:?}: too early");
                tokio::time::advance(Duration::from_secs(1)).await;
                settle().await;
            }
            assert_eq!(rig.requests(), 11);
            assert_eq!((rig.dials(), denials(&log)), (0, 1), "{}", log.text());
            assert!(rig.items.try_recv().is_err(), "the source did not end");
            assert!(!log.text().contains(HOST));
            let at = Instant::now();
            rig.end().await;
            assert_eq!(at.elapsed(), Duration::ZERO, "{vendor:?}");
        }
    });
}

/// The log has one line per change: a source that was denied, connected and is denied again has
/// two.
#[test]
fn a_denial_after_a_connection_is_a_new_line() {
    guarded(true, || async {
        for vendor in VENDORS {
            let log = ThreadLog::start();
            let mut rig = vendor.rig(false);
            rig.one_denial().await;
            let mut camera = vendor.login(&mut rig, PASSWORD).await;
            camera.accept().await;
            rig.connected().await;
            assert_eq!(denials(&log), 1);
            rig.deny(true);
            drop(camera);
            assert!(matches!(
                rig.items.recv().await,
                Some(Ok(SourceItem::Lost { .. }))
            ));
            tokio::time::sleep(PERIOD * 3).await;
            assert_eq!(denials(&log), 2, "{vendor:?}: {}", log.text());
            rig.end().await;
        }
    });
}

/// A refusal ends the retries, before a denial and after one: ten periods without a request to
/// the connector, whatever it would say, until the credential changes, which is tried once.
#[test]
fn a_refused_credential_is_not_tried_again_by_the_retry_of_denials() {
    guarded(true, || async {
        for (vendor, denied_first) in VENDORS.into_iter().flat_map(|v| [(v, true), (v, false)]) {
            let mut rig = vendor.rig(false);
            if denied_first {
                rig.one_denial().await;
            }
            let login = vendor.login(&mut rig, PASSWORD).await;
            login.refuse().await;
            settle().await;
            let requests = rig.requests();
            for denies in [false, true].into_iter().cycle().take(10) {
                rig.deny(denies);
                tokio::time::sleep(PERIOD).await;
            }
            assert_eq!(rig.requests(), requests, "{vendor:?} {denied_first}");
            rig.deny(false);
            rig.store(USER, "pass-2");
            let login = vendor.login(&mut rig, "pass-2").await;
            login.refuse().await;
            let requests = rig.requests();
            tokio::time::sleep(PERIOD).await;
            assert_eq!(rig.requests(), requests, "tried once");
            rig.end().await;
        }
    });
}

/// Denials between logins that get no answer do not make the source forget them: wherever the
/// denials fall, from the third such login in a row on the next one comes 15 minutes later. A
/// login that is accepted starts the count again.
#[test]
fn denials_do_not_reset_the_count_of_unconfirmed_logins() {
    guarded(true, || async {
        // How many logins get no answer before each denial.
        let patterns: [&[usize]; 5] = [&[1, 1, 1, 1], &[2, 1], &[2, 2], &[3, 1], &[1, 3]];
        for (vendor, pattern) in VENDORS.into_iter().flat_map(|v| patterns.map(|p| (v, p))) {
            let log = ThreadLog::start();
            let mut rig = vendor.rig(false);
            let mut logins = Vec::new();
            for unanswered in pattern {
                for _ in 0..*unanswered {
                    drop(vendor.login(&mut rig, PASSWORD).await);
                    logins.push(Instant::now());
                }
                rig.one_denial().await;
            }
            for _ in 0..2 {
                drop(vendor.login(&mut rig, PASSWORD).await);
                logins.push(Instant::now());
            }
            for (n, pair) in logins.windows(2).enumerate().skip(2) {
                let gap = pair[1] - pair[0];
                assert!(gap >= PERIOD, "{vendor:?} {pattern:?}: {gap:?} after {n}");
            }
            settle().await;
            let total = format!("unconfirmed_logins={} ", logins.len());
            assert_eq!(log.matching(&[&total, "waits 15 minutes"]).len(), 1);
            assert_eq!(
                log.matching(&["did not answer"]).len(),
                logins.len(),
                "{vendor:?} {pattern:?}: {}",
                log.text()
            );
            assert_eq!(
                log.matching(&["waits 15 minutes"]).len(),
                logins.len() - 2,
                "{vendor:?} {pattern:?}: {}",
                log.text()
            );

            let mut camera = vendor.login(&mut rig, PASSWORD).await;
            camera.accept().await;
            rig.connected().await;
            drop(camera);
            rig.items.recv().await.unwrap().unwrap();
            drop(vendor.login(&mut rig, PASSWORD).await);
            let at = Instant::now();
            drop(vendor.login(&mut rig, PASSWORD).await);
            assert!(at.elapsed() < Duration::from_mins(1), "quick again");
            rig.end().await;
        }
    });
}

/// A connection for which the camera asked no login (the Dahua driver starts without one) says
/// nothing about the earlier logins: they still count.
#[test]
fn a_connection_without_a_login_does_not_reset_the_count() {
    guarded(true, || async {
        let vendor = Vendor::Dahua;
        let mut rig = vendor.rig(false);
        drop(vendor.login(&mut rig, PASSWORD).await);
        rig.one_denial().await;
        drop(vendor.login(&mut rig, PASSWORD).await);
        let mut camera = cgi_peer::Peer::new(rig.cameras.recv().await.unwrap());
        camera.read().await.unwrap();
        camera.accept().await;
        rig.connected().await;
        drop(camera);
        rig.items.recv().await.unwrap().unwrap();
        drop(vendor.login(&mut rig, PASSWORD).await);
        let third = Instant::now();
        drop(vendor.login(&mut rig, PASSWORD).await);
        assert!(third.elapsed() >= PERIOD, "{:?}", third.elapsed());
        rig.end().await;
    });
}

/// A `next` that is dropped while it waits neither shortens the wait nor starts it over.
#[test]
fn a_dropped_next_keeps_the_time_of_the_next_try() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let target = wardenlens_dahua::Target::new(
            CameraId::new("cam-a").unwrap(),
            Host::new("11.0.0.1").unwrap(),
            NonZeroU16::new(9).unwrap(),
            0,
        );
        let dns = Dns {
            answer: Arc::new(Mutex::new("127.0.0.1".parse().unwrap())),
            calls: Arc::default(),
        };
        let mut source = real_source(target, &dns);
        for minute in 1..=16 {
            let next = tokio::time::timeout(Duration::from_mins(1), source.next()).await;
            assert!(next.is_err(), "{next:?}");
            let tries = if minute < 15 { 1 } else { 2 };
            if minute != 15 {
                assert_eq!(log.matching(&["decision="]).len(), tries, "{minute}");
            }
        }
    });
}

/// The wait after a denial stands in for the drivers' wait after unconfirmed logins.
#[test]
fn the_wait_after_a_denial_is_not_shorter_than_the_drivers_login_wait() {
    for wait in [
        wardenlens_baichuan::UNCONFIRMED_LOGIN_WAIT,
        wardenlens_dahua::UNCONFIRMED_LOGIN_WAIT,
    ] {
        assert!(DENIED_WAIT.as_millis() >= u128::from(wait.as_millis()));
    }
}

// ---- with the real connector ----

/// Answers every name with one address, and counts.
#[derive(Clone)]
struct Dns {
    answer: Arc<Mutex<IpAddr>>,
    calls: Arc<AtomicUsize>,
}

impl Resolver for Dns {
    fn resolve(&self, _: &str) -> impl Future<Output = io::Result<Vec<IpAddr>>> + Send {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(vec![*self.answer.lock().unwrap()]))
    }
}

/// A source over the real connector, in a task of its own, and what it yields.
struct Real {
    dns: Dns,
    listener: TcpListener,
    items: mpsc::UnboundedReceiver<Yielded>,
    task: JoinHandle<()>,
}

fn real(vendor: Vendor, host: &str, answer: &str) -> Real {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
    let (camera, host) = (CameraId::new("cam-a").unwrap(), Host::new(host).unwrap());
    let dns = Dns {
        answer: Arc::new(Mutex::new(answer.parse().unwrap())),
        calls: Arc::default(),
    };
    let (sent, items) = mpsc::unbounded_channel();
    let task = match vendor {
        Vendor::Baichuan => {
            let target = Target {
                camera,
                host,
                port,
                channel: 0,
            };
            tokio::spawn(forward(real_source(target, &dns), sent))
        }
        Vendor::Dahua => {
            let target = wardenlens_dahua::Target::new(camera, host, port, 0);
            tokio::spawn(forward(real_source(target, &dns), sent))
        }
    };
    Real {
        dns,
        listener,
        items,
        task,
    }
}

type RealRecipe<T> = Recipe<T, TokioConnector<Dns>, Stored, Wall, InstantClock>;

fn real_source<T>(target: T, dns: &Dns) -> VendorEvents<RealRecipe<T>>
where
    RealRecipe<T>: Build,
{
    let (_, mode) = tokio::sync::watch::channel(Mode::Privacy);
    VendorEvents::new(Parts {
        camera: CameraId::new("cam-a").unwrap(),
        target,
        connector: TokioConnector::new(mode, dns.clone()),
        credentials: Stored {
            login: Arc::new(Mutex::new(Some((USER.to_owned(), PASSWORD.to_owned())))),
            reads: Arc::default(),
        },
        key: FingerprintKey::random().unwrap(),
        wall: Wall,
        mono: InstantClock::new(),
        seed: 1,
    })
}

async fn forward(mut source: impl SignalSource + Send, sent: mpsc::UnboundedSender<Yielded>) {
    loop {
        let item = source.next().await;
        // An ended source returns its error at once, for ever.
        let ended = item.is_err();
        if sent.send(item).is_err() || ended {
            return;
        }
    }
}

impl Real {
    fn calls(&self) -> usize {
        self.dns.calls.load(Ordering::SeqCst)
    }

    /// The connections made since the last call.
    fn accepts(&self) -> usize {
        std::iter::from_fn(|| self.listener.accept().ok()).count()
    }
}

/// Ten retries. A denial by the mode of an address in the configuration (public, which needs the
/// mode `full`) makes no lookup and no connection. A name is looked up once per retry, because
/// only its answer can change, and a refused answer is not dialled (here one that would reach the
/// listener).
#[test]
fn a_retry_of_a_denial_dials_nothing_and_looks_up_names_only() {
    guarded(true, || async {
        for vendor in VENDORS {
            for (host, answer, verdict, lookups) in [
                ("11.0.0.1", "127.0.0.1", "deny_mode", 0),
                ("cam.example.invalid", "11.0.0.1", "deny_mode", 11),
                ("cam.example.invalid", "0.0.0.0", "deny_class", 11),
            ] {
                let log = ThreadLog::start();
                let mut real = real(vendor, host, answer);
                settle().await;
                for _ in 0..10 {
                    tokio::time::advance(PERIOD).await;
                    settle().await;
                }
                assert_eq!(log.matching(&["egress", verdict]).len(), 11, "{host}");
                assert_eq!((real.calls(), real.accepts()), (lookups, 0), "{host}");
                assert!(real.items.try_recv().is_err());
                assert_eq!(denials(&log), 1);
                real.task.abort();
                assert!(real.task.await.unwrap_err().is_cancelled());
            }
        }
    });
}

/// One wrong answer of the resolver costs 15 minutes: with the right one the source connects with
/// one login. Real time runs while the sockets are in use (see
/// `a_refused_login_waits_for_the_vault_to_change`).
#[test]
fn a_wrong_answer_of_the_resolver_costs_one_period() {
    guarded(false, || async {
        for vendor in VENDORS {
            for wrong in ["0.0.0.0", "11.0.0.1"] {
                let log = ThreadLog::start();
                let mut real = real(vendor, "cam.example.invalid", wrong);
                while denials(&log) == 0 {
                    tokio::task::yield_now().await;
                }
                *real.dns.answer.lock().unwrap() = "127.0.0.1".parse().unwrap();
                tokio::time::pause();
                tokio::time::advance(ALMOST).await;
                settle().await;
                assert_eq!((real.calls(), real.accepts()), (1, 0), "{vendor:?}");
                tokio::time::advance(Duration::from_secs(1)).await;
                tokio::time::resume();

                let listener = real.listener.try_clone().unwrap();
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let wire: TcpStream = listener.accept().await.unwrap().0;
                let mut camera = vendor.first_login(wire, PASSWORD).await.unwrap();
                camera.accept().await;
                assert!(matches!(
                    real.items.recv().await,
                    Some(Ok(SourceItem::Connected { .. }))
                ));
                assert_eq!((real.calls(), real.accepts()), (2, 0), "one connection");
                assert_eq!(denials(&log), 1);
                real.task.abort();
                assert!(real.task.await.unwrap_err().is_cancelled());
            }
        }
    });
}
