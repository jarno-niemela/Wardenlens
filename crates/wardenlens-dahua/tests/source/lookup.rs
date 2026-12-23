//! A credential lookup that takes time: dropped with `next`, or failing after a wait. It comes
//! before the attempt, so neither is one.

use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{SignalSource as _, SourceItem};
use wardenlens_dahua::SessionError;

use crate::rig::{Camera, NONCE, OK, Policy, Rig, Vault, advance, paused, rig, run};

/// Connects and returns the `nc` of the one login the camera saw.
async fn log_in(r: &mut Rig) -> String {
    let (item, (nc, mut camera)) = r
        .with_camera(|mut c| async move {
            let login = c.until_login().await;
            c.send(OK).await;
            (login.param("nc").unwrap_or_default().to_owned(), c)
        })
        .await;
    assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
    r.src.close();
    camera.closed().await;
    nc
}

#[test]
fn a_lookup_dropped_with_next_is_not_an_attempt() {
    paused(async {
        let mut r = rig();
        for _ in 0..3 {
            r.drop_during_lookup(60).await;
        }
        assert_eq!((r.requests(), r.src.unconfirmed_logins()), (0, 0));
        assert_eq!(r.src.state(), ConnectionState::INITIAL);
        let dropped = r.time.ms();
        assert_eq!(log_in(&mut r).await, "00000001");
        assert_eq!(r.requests(), 1);
        assert_eq!(r.time.ms(), dropped, "no wait after a dropped lookup");
        assert_eq!(r.src.last_error(), None);
        assert_eq!(r.src.unconfirmed_logins(), 0);
    });
}

/// The other side of that line: with the credential there, the attempt has begun.
#[test]
fn a_next_dropped_while_it_dials_is_an_abandoned_attempt() {
    paused(async {
        let mut r = rig();
        r.set_policy(Policy::Hang);
        let waited = tokio::time::timeout(std::time::Duration::from_secs(1), r.src.next()).await;
        assert!(waited.is_err(), "{waited:?}");
        assert_eq!((r.requests(), r.src.unconfirmed_logins()), (1, 0));
        r.set_policy(Policy::Dial);
        assert_eq!(log_in(&mut r).await, "00000001");
        // 1 s, then the first delay of the backoff.
        assert_eq!((r.time.ms(), r.requests()), (3_000, 2));
        assert_eq!(r.src.last_error(), Some(&SessionError::Abandoned));
    });
}

/// The same between logins: the counts stay, the wait of 15 minutes is neither skipped nor
/// repeated, and the time between two calls is no failure.
#[test]
fn a_dropped_lookup_changes_no_count_and_no_wait() {
    paused(async {
        let mut r = rig();
        run(&mut r, 60, |mut c| async move {
            c.login_or_close().await;
        })
        .await;
        assert_eq!((r.src.unconfirmed_logins(), r.time.ms()), (2, 60_000));
        let requests = r.requests();
        let error = r.src.last_error().cloned();
        // The second login was at 2 s, so the wait ends at 902 s.
        r.drop_during_lookup(843).await;
        let state = r.src.state();
        assert!(
            matches!(state, ConnectionState::Connecting { .. }),
            "{state:?}"
        );
        advance(60_000).await;
        r.drop_during_lookup(1).await;
        assert_eq!(r.src.state(), state);
        assert_eq!((r.requests(), r.src.unconfirmed_logins()), (requests, 2));
        assert_eq!(r.src.last_error().cloned(), error);
        let dropped = r.time.ms();
        // Its first login broke a connection it was the second request of, so the answer comes on
        // a new one.
        let (src, cameras) = r.parts();
        let (item, nc) = tokio::join!(src.next(), async {
            let mut c = Camera::new(cameras.recv().await.expect("a connection"));
            assert!(!c.login_or_close().await);
            let mut c = Camera::new(cameras.recv().await.expect("a new connection"));
            let login = c.read_digest(NONCE).await;
            c.send(OK).await;
            login.param("nc").unwrap_or_default().to_owned()
        });
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert_eq!((nc.as_str(), r.time.ms()), ("00000003", dropped));
        assert_eq!(r.src.last_error().cloned(), error);
    });
}

#[test]
fn a_lookup_that_fails_after_a_wait_is_retried_and_dials_nothing() {
    paused(async {
        for (vault, want) in [
            (Vault::Broken, SessionError::CredentialUnavailable),
            (Vault::Empty, SessionError::NoCredential),
        ] {
            let mut r = rig();
            *r.vault.lock().unwrap() = vault;
            let release = r.hold_lookup();
            let (time, net, vault) = (r.time.clone(), r.net.clone(), r.vault.clone());
            let (src, cameras) = r.parts();
            let (item, (at, nc)) = tokio::join!(src.next(), async {
                advance(5_000).await;
                release.send(()).expect("the lookup waits");
                // On the paused clock: lets the source see the failure first.
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                *vault.lock().unwrap() = Vault::Has;
                assert_eq!(net.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
                let mut c = Camera::new(cameras.recv().await.expect("a retry"));
                let at = time.ms();
                let login = c.until_login().await;
                c.send(OK).await;
                (at, login.param("nc").unwrap_or_default().to_owned())
            });
            assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
            // The first delay of the backoff, 2 s, after the failure at 5 s.
            assert_eq!((at, nc.as_str(), r.requests()), (7_000, "00000001", 1));
            assert_eq!(r.src.last_error(), Some(&want));
            assert_eq!(r.src.counters().slowed_logins, 0);
        }
    });
}
