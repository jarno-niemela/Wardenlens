//! The supervision around the Dahua driver (#784): what is the same as for Baichuan, on this
//! driver, and the watch over the inferred channel.

use super::both::Vendor;
use super::*;
use crate::test_support::cgi_peer::Peer;

/// The channel the source listens to.
pub(super) const INDEX: u32 = 1;

pub(super) fn target(camera: &str) -> wardenlens_dahua::Target {
    wardenlens_dahua::Target::new(
        CameraId::new(camera).unwrap(),
        Host::new(HOST).unwrap(),
        NonZeroU16::new(8080).unwrap(),
        INDEX,
    )
}

pub(super) fn rig(denies: bool) -> Rig {
    rig_of(denies, target("cam-a"))
}

async fn camera(rig: &mut Rig) -> Peer<DuplexStream> {
    Peer::new(rig.cameras.recv().await.unwrap())
}

async fn refused(rig: &mut Rig, user: &str, password: &str) {
    let mut camera = camera(rig).await;
    camera.login_of(user, password).await;
    camera.refuse().await;
    assert!(camera.read().await.is_none(), "the source hangs up");
}

/// A camera that accepted the login; `Connected` was yielded.
async fn connected(rig: &mut Rig) -> Peer<DuplexStream> {
    let mut camera = camera(rig).await;
    camera.login_of(USER, PASSWORD).await;
    camera.accept().await;
    assert!(matches!(
        rig.items.recv().await,
        Some(Ok(SourceItem::Connected { .. }))
    ));
    camera
}

/// Acceptance: after a refusal ten reconnect ticks with the same credential open no connection;
/// a changed one is tried once, and when that is refused too it is held back in turn.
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
        assert!(rig.items.try_recv().is_err(), "nothing was yielded");
        assert_eq!(log.matching(&["did not answer"]).len(), 0);
        for secret in [HOST, "user-", "pass-"] {
            assert!(!log.text().contains(secret), "{secret}: {}", log.text());
        }
    });
}

/// One warning per login that was sent and got no answer, when it fails; from the second on it
/// says that the next one waits, and that one does.
#[test]
fn each_unconfirmed_login_is_warned_about_once() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        for n in 1..=4_usize {
            let mut asked = camera(&mut rig).await;
            asked.ask_for_digest().await;
            // The driver stops using the connection of the challenge after the first time.
            let mut asked = if n == 1 {
                asked
            } else {
                camera(&mut rig).await
            };
            asked.read_login_of(USER, PASSWORD).await;
            drop(asked);
            settle().await;
            let count = format!("unconfirmed_logins={n} ");
            let warned = log.matching(&["WARN", "camera=cam-a", &count, "did not answer"]);
            assert_eq!(warned.len(), 1, "{n}: {}", log.text());
            let slowed = log.matching(&["WARN", "camera=cam-a", "waits 15 minutes"]);
            assert_eq!(slowed.len(), n.saturating_sub(1), "{n}: {}", log.text());
            if n == 2 {
                let reads = rig.reads();
                tokio::time::advance(Duration::from_mins(14)).await;
                settle().await;
                assert_eq!(rig.reads(), reads);
            }
        }
        assert_eq!(log.matching(&["WARN"]).len(), 4, "{}", log.text());
    });
}

/// As `adv_783`: a credential changed in the vault does not cut the wait after unconfirmed logins
/// short, and its refusal is final too.
#[test]
fn a_changed_credential_does_not_cut_the_unconfirmed_wait_short() {
    guarded(true, || async {
        let mut rig = rig(false);
        for _ in 1..=Vendor::Dahua.quick() {
            drop(Vendor::Dahua.login(&mut rig, PASSWORD).await);
        }
        settle().await;
        let dials = rig.dials();
        rig.store(USER, "pass-2");
        tokio::time::sleep(Duration::from_mins(14)).await;
        assert_eq!(rig.dials(), dials);
        let login = Vendor::Dahua.login(&mut rig, "pass-2").await;
        login.refuse().await;
        settle().await;
        let dials = rig.dials();
        rig.ten_ticks().await;
        assert_eq!(rig.dials(), dials);
    });
}

#[test]
fn close_hangs_up() {
    guarded(true, || async {
        let mut rig = rig(false);
        let mut camera = connected(&mut rig).await;
        rig.stop.cancel();
        rig.task.await.unwrap();
        assert!(camera.read().await.is_none(), "closed");
    });
}

fn warnings(log: &ThreadLog) -> usize {
    log.matching(&["WARN", "camera=cam-a", "only for other channels"])
        .len()
}

/// Motion that arrives for other channels only is one warning for the life of the source, while
/// the connection stays up and across reconnects; looking costs neither the connection nor an
/// event of the source's own channel later.
#[test]
fn events_of_other_channels_only_are_warned_about_once() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let mut camera = connected(&mut rig).await;
        settle().await;
        // Nothing arrives: nothing to say, however often it is looked at.
        for _ in 0..3 {
            tokio::time::advance(LOOK_EVERY).await;
            settle().await;
        }
        assert_eq!(warnings(&log), 0, "{}", log.text());
        for round in 0..5 {
            camera.motion(round % 2 == 0, INDEX - 1).await;
            settle().await;
            assert_eq!(warnings(&log), usize::from(round > 0));
            tokio::time::advance(LOOK_EVERY).await;
            settle().await;
            assert_eq!(warnings(&log), 1, "{round}: {}", log.text());
        }
        assert_eq!(rig.dials(), 1, "the connection was kept");
        drop(camera);
        assert!(matches!(
            rig.items.recv().await,
            Some(Ok(SourceItem::Lost { .. }))
        ));
        let mut camera = connected(&mut rig).await;
        camera.motion(true, INDEX - 1).await;
        settle().await;
        tokio::time::advance(LOOK_EVERY).await;
        settle().await;
        assert_eq!(warnings(&log), 1, "{}", log.text());
        camera.motion(true, INDEX).await;
        assert!(matches!(
            rig.items.recv().await,
            Some(Ok(SourceItem::Signal(_)))
        ));
        assert!(!log.text().contains(HOST));
    });
}

/// A connection that ends before the first look still tells.
#[test]
fn a_short_connection_with_other_channels_only_is_warned_about() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let mut camera = connected(&mut rig).await;
        camera.motion(true, INDEX + 1).await;
        drop(camera);
        rig.items.recv().await.unwrap().unwrap();
        assert_eq!(warnings(&log), 1, "{}", log.text());
    });
}

/// A camera of several channels sends the others' events too: no warning once its own arrived.
#[test]
fn other_channels_next_to_the_own_one_are_no_warning() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let mut camera = connected(&mut rig).await;
        camera.motion(true, INDEX).await;
        rig.items.recv().await.unwrap().unwrap();
        for on in [true, false, true] {
            camera.motion(on, INDEX - 1).await;
            settle().await;
            tokio::time::advance(LOOK_EVERY).await;
            settle().await;
        }
        drop(camera);
        rig.items.recv().await.unwrap().unwrap();
        assert_eq!(warnings(&log), 0, "{}", log.text());
    });
}

/// The count is looked at only while a connection is up, because a look during an attempt would
/// abandon the attempt and its login; and only until the question is settled.
#[test]
fn the_channel_is_looked_at_only_on_a_live_connection_and_until_it_is_known() {
    let camera = CameraId::new("cam-a").unwrap();
    let source = wardenlens_core::events::EventSource::Cgi;
    let at = wardenlens_core::events::Arrival {
        wall: wardenlens_core::time::UnixMs::new(1_700_000_000_000).unwrap(),
        mono: wardenlens_core::time::MonoMs::from_millis(1),
    };
    let connected = SourceItem::Connected {
        camera: camera.clone(),
        source,
        at,
    };
    let lost = SourceItem::Lost {
        camera: camera.clone(),
        source,
        at,
    };
    let signal = SourceItem::Signal(wardenlens_core::events::RawSignal::new(
        camera.clone(),
        wardenlens_core::events::EventKind::Motion,
        source,
        SignalState::Active,
        at,
    ));
    let mut watch = ChannelWatch::default();
    assert!(!watch.undecided(), "before the first connection");
    watch.item(&connected);
    assert!(watch.undecided());
    watch.item(&lost);
    assert!(!watch.undecided(), "between connections");
    watch.item(&connected);
    watch.report(&camera, Some(1));
    assert!(!watch.undecided(), "it was reported");

    let mut watch = ChannelWatch::default();
    watch.item(&connected);
    watch.item(&signal);
    assert!(!watch.undecided(), "its own channel sends events");
}
