//! The Baichuan source through `run` (#783): a fake camera on loopback, built from the crate's own
//! codec, behind the real egress connector; the real driver, engine, index and router. Synthetic
//! data only. The parts that do not depend on the protocol also serve `cgi_784`. As in `events_315`, these tests wait on conditions with a hang guard.

use std::sync::atomic::{AtomicI64, Ordering};

use secrecy::SecretString;
use wardenlens_baichuan::Target;
use wardenlens_core::camera::{Credential, CredentialSource};
use wardenlens_core::events::{EndReason, EventId, EventSource};
use wardenlens_core::mode::Mode;
use wardenlens_egress::{SystemResolver, TokioConnector};
use wardenlens_ingest::InstantClock;

use super::events_315::{Wall, Ws, start_events};
use super::*;
use crate::test_support::baichuan_peer::{AES, Peer};
use crate::test_support::{ThreadLog, cgi_peer, guarded};

pub(super) const USER: &str = "user-7Qx";
pub(super) const PASSWORD: &str = "pass-7Qx";
/// A loopback address no other part of the test uses, so the log can be searched for it.
pub(super) const HOST: &str = "127.0.0.77";
pub(super) const GUARD: Duration = Duration::from_secs(120);

/// Has the login, or is broken.
#[derive(Clone, Copy)]
pub(super) enum Stored {
    Has,
    Panics,
}

impl CredentialSource for Stored {
    type Error = std::convert::Infallible;

    fn credential(
        &self,
        _: &CameraId,
    ) -> impl Future<Output = Result<Option<Credential>, Self::Error>> + Send {
        match self {
            Self::Has => std::future::ready(Ok(Some(Credential::new(
                USER,
                SecretString::from(PASSWORD.to_owned()),
            )))),
            Self::Panics => panic!("a source that panics (synthetic)"),
        }
    }
}

/// The enum `serve` uses, with the login and the wall clock of the test.
type Source = CameraEvents<
    NoSource,
    BaichuanEvents<TokioConnector<SystemResolver>, Stored, Wall, InstantClock>,
    DahuaEvents<TokioConnector<SystemResolver>, Stored, Wall, InstantClock>,
>;

/// Which vendor's source and camera a test uses.
#[derive(Debug, Clone, Copy)]
pub(super) enum Protocol {
    Baichuan,
    Cgi,
}

pub(super) struct Site783 {
    connector: TokioConnector<SystemResolver>,
    mono: InstantClock,
    pub(super) wall: Arc<AtomicI64>,
}

impl Site783 {
    pub(super) fn new() -> Self {
        let (_, mode) = watch::channel(Mode::Privacy);
        Self {
            connector: TokioConnector::new(mode, SystemResolver),
            mono: InstantClock::new(),
            wall: Arc::new(AtomicI64::new(now_ms())),
        }
    }

    pub(super) fn input(
        &self,
        protocol: Protocol,
        camera: &str,
        (host, port): (&str, u16),
        credentials: Stored,
    ) -> EventInput<Source> {
        let camera = CameraId::new(camera).unwrap();
        let host = Host::new(host).unwrap();
        let port = NonZeroU16::new(port).unwrap();
        let (channel, source) = match protocol {
            Protocol::Baichuan => {
                let target = Target {
                    camera: camera.clone(),
                    host,
                    port,
                    channel: 0,
                };
                let source = BaichuanEvents::new(self.parts(&camera, target, credentials));
                (
                    EventSource::Baichuan,
                    CameraEvents::Baichuan(Box::new(source)),
                )
            }
            Protocol::Cgi => {
                let target = wardenlens_dahua::Target::new(camera.clone(), host, port, 0);
                let source = DahuaEvents::new(self.parts(&camera, target, credentials));
                (EventSource::Cgi, CameraEvents::Dahua(Box::new(source)))
            }
        };
        EventInput {
            camera,
            channel,
            source,
        }
    }

    fn parts<T>(
        &self,
        camera: &CameraId,
        target: T,
        credentials: Stored,
    ) -> VendorParts<T, TokioConnector<SystemResolver>, Stored, Wall, InstantClock> {
        let hosts = Hosts::new(FingerprintKey::random().unwrap());
        VendorParts {
            camera: camera.clone(),
            target,
            connector: self.connector.for_camera(camera.clone()),
            credentials,
            guard: hosts.guard(&Host::new(HOST).unwrap(), NonZeroU16::MIN),
            wall: Wall(Arc::clone(&self.wall)),
            mono: self.mono,
            seed: 1,
        }
    }

    pub(super) fn inputs(&self, sources: Vec<EventInput<Source>>) -> EventInputs<Source> {
        let wall = Arc::clone(&self.wall);
        EventInputs::new(self.mono, sources)
            .with_wall(move || Timestamp::from_unix_millis(wall.load(Ordering::SeqCst)))
    }
}

pub(super) async fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind((HOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

async fn connected(listener: &TcpListener) -> Peer<TcpStream> {
    let mut peer = Peer::new(listener.accept().await.unwrap().0, AES, PASSWORD);
    let login = peer.login_of(USER, PASSWORD).await;
    peer.accept(login).await;
    peer
}

/// Acceptance: a motion push is an event on the event socket and in the list route, stamped by
/// the injected clock; the stop sends the camera a logout, is clean, and closes the event before
/// the index closes; and no log line has the camera's host, login or display name.
#[test]
fn a_motion_push_is_an_event_on_the_socket_and_in_the_list() {
    guarded(false, || async {
        let log = ThreadLog::start();
        let site = Site::new();
        let (listener, port) = listen().await;
        let parts = Site783::new();
        let source = parts.input(Protocol::Baichuan, "cam-bc", (HOST, port), Stored::Has);
        let svc = start_events(&site, Vec::new(), parts.inputs(vec![source])).await;
        let mut ws = Ws::connect(svc.addr, &svc.token).await;
        ws.until("snapshot").await;

        let mut peer = connected(&listener).await;
        let arrival = parts.wall.load(Ordering::SeqCst);
        peer.motion(true).await;
        let message = ws.until("event").await;
        assert_eq!(message["change"], "opened");
        assert_eq!(message["event"]["camera"], "cam-bc");
        assert_eq!(message["event"]["kind"], "motion");
        assert_eq!(message["event"]["sources"], serde_json::json!(["baichuan"]));
        assert_eq!(message["event"]["started_at"], arrival);
        let id = message["event"]["id"].clone();
        eventually("the event is listed", || async {
            let (status, body) = svc.get("/api/v1/events?camera=cam-bc").await;
            status == 200
                && body["events"]
                    .as_array()
                    .is_some_and(|e| e.len() == 1 && e[0]["id"] == id)
        })
        .await;

        let stop = tokio::spawn(svc.shutdown());
        let (logout, _) = peer.read().await.unwrap();
        assert_eq!(logout.id, 2);
        assert!(peer.read().await.is_none());
        let (_, result) = stop.await.unwrap();
        assert_eq!(result.unwrap(), Stopped::Clean);
        let index = Index::open(site.config.database_path()).unwrap();
        let id = EventId::new(id.as_u64().unwrap()).unwrap();
        let event = index.get_event(id).unwrap().unwrap();
        assert_eq!(event.end_reason(), Some(EndReason::Restart));

        let text = log.text();
        assert!(text.contains("camera=cam-bc"), "{text}");
        for private in [HOST, USER, PASSWORD, "Test camera"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
    });
}

/// How the source of `cam-ok` fails.
#[derive(Debug, Clone, Copy)]
pub(super) enum Failure {
    Refused,
    /// The camera hangs up on the login.
    Dropped,
    /// The connector denies the address.
    Denied,
    /// See `events_315` for what a panic means in a release build.
    Panics,
}

impl Failure {
    pub(super) const ALL: [Self; 4] = [Self::Refused, Self::Dropped, Self::Denied, Self::Panics];
}

/// Acceptance: whatever happens to the Baichuan source of a camera, that camera records and its
/// live view runs, and the events of another camera keep coming.
#[tokio::test(flavor = "multi_thread")]
async fn a_failing_source_touches_neither_recording_nor_live_view_nor_other_events() {
    for failure in Failure::ALL {
        tokio::time::timeout(GUARD, isolated(Protocol::Baichuan, failure))
            .await
            .unwrap_or_else(|_| panic!("{failure:?} did not finish"));
    }
}

/// The camera reads the login, and refuses it or hangs up on it.
async fn fail_login(protocol: Protocol, wire: TcpStream, refuses: bool) {
    match protocol {
        Protocol::Baichuan => {
            let mut peer = Peer::new(wire, AES, PASSWORD);
            let login = peer.login_of(USER, PASSWORD).await;
            if refuses {
                peer.refuse(login).await;
                assert!(peer.read().await.is_none());
            }
        }
        Protocol::Cgi => {
            let mut peer = cgi_peer::Peer::new(wire);
            peer.login_of(USER, PASSWORD).await;
            if refuses {
                peer.refuse().await;
                assert!(peer.read().await.is_none());
            }
        }
    }
}

pub(super) async fn isolated(protocol: Protocol, failure: Failure) {
    let site = Site::new();
    let parts = Site783::new();
    let (bad, bad_port) = listen().await;
    let (good, good_port) = listen().await;
    let (host, stored) = match failure {
        Failure::Refused | Failure::Dropped => (HOST, Stored::Has),
        Failure::Denied => ("11.0.0.1", Stored::Has),
        Failure::Panics => (HOST, Stored::Panics),
    };
    let events = parts.inputs(vec![
        parts.input(protocol, "cam-ok", (host, bad_port), stored),
        parts.input(protocol, "cam-other", (HOST, good_port), Stored::Has),
    ]);
    let (tx, rx) = mpsc::unbounded_channel();
    let probe: LiveProbe = Arc::default();
    let tuning = Tuning {
        live_probe: Some(Arc::clone(&probe)),
        ..quick()
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cameras = vec![CameraInput {
        registration: None,
        camera: camera("cam-ok", "192.0.2.10"),
        source: Fake::Live(Some(rx)),
        sub: None,
    }];
    let svc = site.start_events(cameras, events, tuning, listener, addr, StatvfsUsage);
    let mut ws = Ws::connect(svc.addr, &svc.token).await;
    ws.until("snapshot").await;

    // The source has failed before anything is judged (a denial or a panic needs no camera).
    if matches!(failure, Failure::Refused | Failure::Dropped) {
        let wire = bad.accept().await.unwrap().0;
        fail_login(protocol, wire, matches!(failure, Failure::Refused)).await;
    }
    // Kept, so that the other camera stays connected.
    let _other = match protocol {
        Protocol::Baichuan => {
            let mut peer = connected(&good).await;
            peer.motion(true).await;
            (Some(peer), None)
        }
        Protocol::Cgi => {
            let mut peer = cgi_peer::Peer::new(good.accept().await.unwrap().0);
            peer.login_of(USER, PASSWORD).await;
            peer.accept().await;
            peer.motion(true, 0).await;
            (None, Some(peer))
        }
    };
    let message = ws.until("event").await;
    assert_eq!(message["event"]["camera"], "cam-other", "{failure:?}");

    for f in frames(0, 22, now_ms() - 3_600_000) {
        tx.send(f).unwrap();
    }
    eventually("two segments are listed", || async {
        let (status, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
        status == 200 && body["segments"].as_array().is_some_and(|s| s.len() == 2)
    })
    .await;
    eventually("cam-ok is streaming", || async {
        let (_, c) = svc.get("/api/v1/cameras/cam-ok").await;
        c["connection"]["state"] == "streaming"
    })
    .await;
    let hubs = probe.lock().unwrap().clone();
    assert_eq!(hubs.len(), 1);
    assert!(hubs[0].closed_reason().is_none(), "the live hub is open");
    let (_, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean, "{failure:?}");
}

mod adv_783;
