//! Adversary tests of #783: the login limits across the drivers that replace a refused one.

use super::*;

/// Moves the clock in small steps until another connection is opened, for at most `limit`.
async fn dialled_within(rig: &Rig, dials: usize, limit: Duration) -> bool {
    for _ in 0..limit.as_secs() {
        settle().await;
        if rig.dials() > dials {
            return true;
        }
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    settle().await;
    rig.dials() > dials
}

/// After three logins without an answer the 15-minute wait is not cut short by a new credential in
/// the vault; that one is then sent once, and its refusal is final too.
#[test]
fn a_changed_credential_does_not_cut_the_unconfirmed_wait_short() {
    guarded(true, || async {
        let mut rig = rig(false);
        for n in 1..=3 {
            assert!(dialled_within(&rig, n - 1, Duration::from_mins(1)).await);
            let mut camera = rig.camera(AES, PASSWORD).await;
            camera.login_of(USER, PASSWORD).await;
            drop(camera);
            settle().await;
        }
        rig.store(USER, "pass-2");
        assert!(!dialled_within(&rig, 3, Duration::from_mins(14)).await);
        assert!(dialled_within(&rig, 3, Duration::from_mins(2)).await);
        refused(&mut rig, USER, "pass-2").await;
        rig.ten_ticks().await;
        assert_eq!(rig.dials(), 4);
    });
}
