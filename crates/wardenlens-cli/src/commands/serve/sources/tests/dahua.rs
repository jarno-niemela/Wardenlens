//! The Dahua source that is built for a camera (#784), as `serve` builds it, against a fake camera
//! on loopback.

use super::*;
use crate::test_support::cgi_peer::Peer;

/// A catalogue entry whose events are the CGI's on the port of the fake camera.
fn entry(port: u16) -> CatalogueEntry {
    CatalogueEntry::from_toml_str(&format!(
        "vendor = \"Acme\"\nmodel = \"M1\"\nsupport = \"partial\"\n\
         [[protocols]]\nkind = \"dahua_cgi\"\nport = {port}\n\
         [[events]]\nkind = \"motion\"\nsource = \"cgi\"\nstatus = \"observed\"\n\
         [[evidence]]\nreference = \"synthetic\"\n"
    ))
    .unwrap()
}

fn camera_record(main: &str, basic: bool) -> CameraRecord {
    CameraRecord::new(
        CameraId::new("cam-a").unwrap(),
        ModelRef::new("acme", "m1").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new(main).unwrap(), None),
    )
    .with_allow_basic_auth(basic)
}

fn stored(site: &Site, password: &str) {
    let login = Some((USER, password));
    site.add_model("cam-a", ("acme", "m1"), true, true, login, None);
}

async fn camera(listener: &TcpListener) -> Peer<TcpStream> {
    Peer::new(listener.accept().await.unwrap().0)
}

fn port(listener: &TcpListener) -> u16 {
    listener.local_addr().unwrap().port()
}

/// Acceptance, with everything as in production but the camera and its port: a refused login is
/// followed by ten reconnect ticks without a connection; the login changed in the vault is tried
/// once, without a restart, and the motion of the camera's channel (3 in its stream path, so
/// index 2) arrives and not another's; no line of the log has the host, the login or the display
/// name. For the paused clock see `a_refused_login_waits_for_the_vault_to_change`.
#[test]
fn a_refused_dahua_login_waits_for_the_vault_to_change() {
    guarded(false, || async {
        let log = ThreadLog::start();
        let site = Site::new();
        stored(&site, PASSWORD);
        let (listener, probe) = listeners();
        let record = camera_record("/cam/realmonitor?channel=3&subtype=0", false);
        let (mut received, task) = run_record(&site, entry(port(&listener)), &record);

        let mut peer = camera(&listener).await;
        peer.login_of(USER, PASSWORD).await;
        peer.refuse().await;
        assert!(peer.read().await.is_none());
        while log
            .matching(&["refused the login", "camera=cam-a"])
            .is_empty()
        {
            tokio::task::yield_now().await;
        }

        tokio::time::pause();
        for _ in 0..10 {
            tokio::time::advance(Duration::from_secs(30)).await;
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
        }
        assert_eq!(connections_waiting(&probe), 0);
        assert_eq!(
            log.matching(&["egress", "allow", "camera=\"cam-a\""]).len(),
            1,
            "one request, by the camera's own handle: {}",
            log.text()
        );
        stored(&site, "pass-new");
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();

        let mut peer = camera(&listener).await;
        peer.login_of(USER, "pass-new").await;
        peer.accept().await;
        assert!(matches!(
            received.recv().await,
            Some(SourceItem::Connected { .. })
        ));
        // Stops, so that one taken for the camera's own would be a signal of the other state.
        peer.motion(false, 0).await;
        peer.motion(false, 3).await;
        peer.motion(true, 2).await;
        let Some(SourceItem::Signal(signal)) = received.recv().await else {
            panic!("a signal");
        };
        assert_eq!(
            (signal.kind, signal.source, signal.state),
            (EventKind::Motion, EventSource::Cgi, SignalState::Active)
        );
        assert!(peer.read().await.is_none(), "the enum passes the close on");
        task.await.unwrap();
        assert_eq!(connections_waiting(&probe), 0);
        let text = log.text();
        for private in ["127.0.0.1", "192.0.2.10", "user-", "pass-", "Synthetic"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
    });
}

/// Acceptance: a camera that offers only Basic gets the password when the camera's opt-in is on,
/// and no credential at all when it is not, which is the default.
#[test]
fn basic_is_sent_only_with_the_opt_in_of_the_camera() {
    guarded(false, || async {
        for (basic, want) in [
            (false, None),
            (true, Some("Basic dXNlci03UXg6cGFzcy03UXg=".to_owned())),
        ] {
            let site = Site::new();
            stored(&site, PASSWORD);
            let (listener, _probe) = listeners();
            let record = camera_record("/cam?channel=1", basic);
            assert_eq!(record.allow_basic_auth(), basic);
            let (_received, task) = run_record(&site, entry(port(&listener)), &record);
            let mut peer = camera(&listener).await;
            assert_eq!(peer.basic_login().await, want, "opt-in {basic}");
            task.abort();
        }
    });
}

/// A camera whose channel is not known gets no source and one line, by its id.
#[test]
fn a_camera_without_a_channel_gets_no_source_and_one_line() {
    guarded(false, || async {
        let log = ThreadLog::start();
        let site = Site::new();
        let catalogue = [entry(8123)];
        let sources = Sources::new(&site.config, &catalogue, InstantClock::new()).unwrap();
        let host = Host::new("192.0.2.10").unwrap();
        let input = sources.build(&camera_record("/s1?channel=0", false), (&host, None), 0);
        assert!(input.is_none());
        let lines = log.matching(&["WARN", "camera=cam-a", "no event source", "channel="]);
        assert_eq!(lines.len(), 1, "{}", log.text());
        assert_eq!(log.text().lines().count(), 1, "{}", log.text());
        assert!(!log.text().contains("192.0.2.10"));
    });
}

/// A camera at a public address is denied at the default mode, and nothing is dialled.
#[test]
fn the_connector_of_a_dahua_source_runs_at_the_default_mode() {
    guarded(false, || async {
        let site = Site::new();
        stored(&site, PASSWORD);
        let catalogue = [entry(9)];
        let sources = Sources::new(&site.config, &catalogue, InstantClock::new()).unwrap();
        let host = Host::new("11.0.0.1").unwrap();
        let mut input = sources
            .build(&camera_record("/s1?channel=1", false), (&host, None), 0)
            .unwrap();
        assert_eq!(
            input.source.next().await,
            Err(wardenlens_core::events::SourceError::EgressDenied)
        );
    });
}

/// `close` ends the session by itself, before the source is dropped.
#[test]
fn close_ends_the_session_of_a_source_that_is_still_held() {
    guarded(false, || async {
        let site = Site::new();
        stored(&site, PASSWORD);
        let (listener, _probe) = listeners();
        let catalogue = [entry(port(&listener))];
        let sources = Sources::new(&site.config, &catalogue, InstantClock::new()).unwrap();
        let host = Host::new("127.0.0.1").unwrap();
        let record = camera_record("/s1?channel=1", false);
        let mut source = sources.build(&record, (&host, None), 0).unwrap().source;
        let (connected, mut peer) = tokio::join!(source.next(), async {
            let mut peer = camera(&listener).await;
            peer.login_of(USER, PASSWORD).await;
            peer.accept().await;
            peer
        });
        assert!(matches!(connected, Ok(SourceItem::Connected { .. })));
        source.close().await;
        assert!(peer.read().await.is_none(), "closed");
        assert_eq!(
            source.next().await,
            Err(wardenlens_core::events::SourceError::Closed)
        );
    });
}
