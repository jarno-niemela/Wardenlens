//! The decision over the whole catalogue, and the source it builds, as `serve` builds it (the
//! egress connector, the vault), against a fake camera on loopback.

use std::num::NonZeroU16;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;
use wardenlens_core::camera::{CameraId, CredentialSource, ModelRef, RtspPath, StreamSet};
use wardenlens_core::events::{EventKind, SignalSource, SignalState, SourceItem};

use super::super::tests::Site;
use super::*;
use crate::test_support::baichuan_peer::{AES, Peer};
use crate::test_support::{ThreadLog, guarded};
use crate::wiring::EventDriver;

mod dahua;

const USER: &str = "user-7Qx";
const PASSWORD: &str = "pass-7Qx";

/// The sources as `serve` makes them.
fn sources_of<'a>(site: &Site, catalogue: &'a [CatalogueEntry]) -> Sources<'a> {
    Sources::new(
        &site.config,
        catalogue,
        InstantClock::new(),
        FingerprintKey::random(),
    )
}

/// Returns when the source has done all it can before the clock moves: the reads take turns, so the
/// reads that were asked for before this one have ended, and no vault handle is open.
async fn settled(credentials: &VaultCredentials) {
    let camera = CameraId::new("cam-a").unwrap();
    for _ in 0..2 {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        credentials.credential(&camera).await.unwrap();
    }
}

fn record(id: &str, model: ModelRef) -> CameraRecord {
    CameraRecord::new(
        CameraId::new(id).unwrap(),
        model,
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new("/s1").unwrap(), None),
    )
}

/// Acceptance (TEST-9): for every entry of the catalogue the source that is built, its channel
/// and its port are those of the entry's own events and protocols tables. (The Dahua target shows
/// neither port nor channel: the tests of `event_channel` and of [`dahua`] cover them.)
#[test]
fn every_catalogue_entry_gets_the_source_its_events_table_names() {
    let site = Site::new();
    let catalogue = crate::commands::camera::catalogue().unwrap();
    let sources = sources_of(&site, &catalogue);
    let host = Host::new("192.0.2.10").unwrap();
    let mut built = Vec::new();
    for entry in &catalogue {
        let model = ModelRef::from_entry(entry).unwrap();
        let listed: Vec<&str> = entry.events.iter().map(|e| e.source.as_str()).collect();
        let input = sources.build(&record("cam-a", model), (&host, None), 0);
        let got = match input.as_ref().map(|i| (i.channel, &i.source)) {
            None => "none",
            Some((EventSource::Onvif, ServeSource::Onvif(_))) => "onvif",
            Some((EventSource::Baichuan, ServeSource::Baichuan(source))) => {
                let target = source.target();
                assert_eq!(target.camera.as_str(), "cam-a");
                assert_eq!(target.host, host);
                assert_eq!(target.channel, 0);
                let ports: Vec<_> = entry
                    .protocols
                    .iter()
                    .filter(|p| p.kind.as_str() == "baichuan")
                    .map(|p| p.port)
                    .collect();
                assert_eq!(ports, [Some(target.port.get())]);
                "baichuan"
            }
            Some((EventSource::Cgi, ServeSource::Dahua(_))) => "cgi",
            Some((channel, _)) => panic!("the channel {channel:?} is not the source's"),
        };
        let want = ["baichuan", "cgi", "onvif"]
            .into_iter()
            .find(|c| listed.contains(c))
            .unwrap_or("none");
        assert_eq!(got, want, "{} {}", entry.vendor, entry.model);
        built.push(got);
    }
    for answer in ["none", "onvif", "baichuan", "cgi"] {
        assert!(built.contains(&answer), "no entry gives {answer}");
    }
}

/// A catalogue entry whose events are Baichuan's on the port of the fake camera.
fn synthetic_entry(port: u16) -> CatalogueEntry {
    CatalogueEntry::from_toml_str(&format!(
        "vendor = \"Acme\"\nmodel = \"M1\"\nsupport = \"partial\"\n\
         [[protocols]]\nkind = \"baichuan\"\nport = {port}\n\
         [[events]]\nkind = \"motion\"\nsource = \"baichuan\"\nstatus = \"observed\"\n\
         [[evidence]]\nreference = \"synthetic\"\n"
    ))
    .unwrap()
}

async fn camera(listener: &TcpListener, password: &str) -> Peer<TcpStream> {
    Peer::new(listener.accept().await.unwrap().0, AES, password)
}

fn connections_waiting(listener: &std::net::TcpListener) -> usize {
    std::iter::from_fn(|| listener.accept().ok()).count()
}

/// A loopback listener, and a handle that counts what waits in its queue without waiting.
fn listeners() -> (TcpListener, std::net::TcpListener) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let probe = listener.try_clone().unwrap();
    (TcpListener::from_std(listener).unwrap(), probe)
}

/// Runs the source `serve` would build for a camera on loopback until it has yielded two items,
/// then closes it. The credentials are the source's own, on the same queue.
fn run_source(site: &Site, port: u16) -> Running {
    let record = record("cam-a", ModelRef::new("acme", "m1").unwrap());
    run_record(site, synthetic_entry(port), &record)
}

type Running = (
    UnboundedReceiver<SourceItem>,
    JoinHandle<()>,
    VaultCredentials,
);

fn run_record(site: &Site, entry: CatalogueEntry, record: &CameraRecord) -> Running {
    let catalogue = [entry];
    let sources = sources_of(site, &catalogue);
    let credentials = sources.credentials.clone();
    let host = Host::new("127.0.0.1").unwrap();
    let mut source = sources.build(record, (&host, None), 0).unwrap().source;
    let (items, received) = unbounded_channel();
    let task = tokio::spawn(async move {
        for _ in 0..2 {
            items.send(source.next().await.unwrap()).unwrap();
        }
        source.close().await;
    });
    (received, task, credentials)
}

/// Two cameras that are stored at one host and port share their logins: what the host refused for
/// one is not sent for the other.
#[test]
fn cameras_on_one_host_do_not_send_the_same_wrong_login_twice() {
    guarded(false, || async {
        let log = ThreadLog::start();
        let site = Site::new();
        let ids = ["cam-a", "cam-b"];
        for id in ids {
            let login = Some((USER, PASSWORD));
            site.add_model(id, ("acme", "m1"), true, true, login, None);
        }
        let (listener, probe) = listeners();
        let catalogue = [synthetic_entry(listener.local_addr().unwrap().port())];
        let sources = sources_of(&site, &catalogue);
        let tasks = ids.map(|id| {
            let record = record(id, ModelRef::new("acme", "m1").unwrap());
            let host = Host::new("127.0.0.1").unwrap();
            let mut source = sources.build(&record, (&host, None), 0).unwrap().source;
            tokio::spawn(async move { source.next().await })
        });
        let mut peer = camera(&listener, PASSWORD).await;
        let login = peer.login_of(USER, PASSWORD).await;
        peer.refuse(login).await;
        while log.matching(&["WARN", "refused_for=cam-"]).is_empty() {
            tokio::task::yield_now().await;
        }
        assert_eq!(connections_waiting(&probe), 0);
        assert_eq!(log.matching(&["egress", "allow"]).len(), 1, "one request");
        for task in tasks {
            task.abort();
        }
    });
}

/// Acceptance, with everything as in production but the camera and its port: a refused login is
/// followed by ten reconnect ticks without a connection; the login changed in the vault is tried
/// once, without a restart, and its motion arrives; no line of the log has the host, the login or
/// the display name.
///
/// Real time runs while the sockets are in use and is paused only for the ticks, where the source
/// uses none, so the pause cannot fire one of its timeouts.
#[test]
fn a_refused_login_waits_for_the_vault_to_change() {
    guarded(false, || async {
        let log = ThreadLog::start();
        let site = Site::new();
        let store = |password: &str| {
            site.add_model(
                "cam-a",
                ("acme", "m1"),
                true,
                true,
                Some((USER, password)),
                None,
            );
        };
        store(PASSWORD);
        let (listener, probe) = listeners();
        let (mut received, task, credentials) =
            run_source(&site, listener.local_addr().unwrap().port());

        let mut peer = camera(&listener, PASSWORD).await;
        let login = peer.login_of(USER, PASSWORD).await;
        peer.refuse(login).await;
        assert!(peer.read().await.is_none());
        while log
            .matching(&["refused the login", "camera=cam-a"])
            .is_empty()
        {
            tokio::task::yield_now().await;
        }

        tokio::time::pause();
        settled(&credentials).await;
        for _ in 0..10 {
            tokio::time::advance(Duration::from_secs(30)).await;
            settled(&credentials).await;
        }
        assert_eq!(connections_waiting(&probe), 0);
        assert_eq!(log.matching(&["egress", "allow"]).len(), 1, "one request");
        assert_eq!(
            log.matching(&["egress", "allow", "camera=\"cam-a\""]).len(),
            1,
            "the egress event names the camera: {}",
            log.text()
        );
        store("pass-new");
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();

        let mut peer = camera(&listener, "pass-new").await;
        let login = peer.login_of(USER, "pass-new").await;
        peer.accept(login).await;
        assert!(matches!(
            received.recv().await,
            Some(SourceItem::Connected { .. })
        ));
        peer.motion(true).await;
        let Some(SourceItem::Signal(signal)) = received.recv().await else {
            panic!("a signal");
        };
        assert_eq!(
            (signal.kind, signal.source, signal.state),
            (
                EventKind::Motion,
                EventSource::Baichuan,
                SignalState::Active
            )
        );
        let (logout, _) = peer.read().await.unwrap();
        assert_eq!(logout.id, 2, "the enum passes the close on");
        task.await.unwrap();
        assert_eq!(connections_waiting(&probe), 0);
        let text = log.text();
        for private in ["127.0.0.1", "192.0.2.10", "user-", "pass-", "Synthetic"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
    });
}

/// The connector denies the source by the mode, and the source waits instead of ending.
async fn is_denied(source: &mut ServeSource) {
    let log = ThreadLog::start();
    let denied = async {
        while log.matching(&["WARN", "event source is denied"]).is_empty() {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        ended = source.next() => panic!("{ended:?}"),
        () = denied => {}
    }
    assert_eq!(log.matching(&["egress", "deny_mode"]).len(), 1);
    assert!(log.matching(&["allow"]).is_empty(), "{}", log.text());
}

/// A Baichuan camera at a public address is denied at the default mode, and nothing is sent.
#[test]
fn the_connector_runs_at_the_default_mode() {
    guarded(false, || async {
        let site = Site::new();
        site.add_model(
            "cam-a",
            ("acme", "m1"),
            true,
            true,
            Some((USER, PASSWORD)),
            None,
        );
        let catalogue = [synthetic_entry(9)];
        let sources = sources_of(&site, &catalogue);
        let mut input = sources
            .build(
                &record("cam-a", ModelRef::new("acme", "m1").unwrap()),
                (&Host::new("11.0.0.1").unwrap(), None),
                0,
            )
            .unwrap();
        is_denied(&mut input.source).await;
    });
}
