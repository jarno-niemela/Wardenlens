//! Adversarial tests, round 2 (#784): the re-check of a refused credential.

use tokio::time::timeout;

use super::both::VENDORS;
use super::*;

const PERIOD: Duration = Duration::from_mins(15);

fn guard_of_host() -> Arc<Guard> {
    Hosts::new(FingerprintKey::random().unwrap())
        .guard(&Host::new(HOST).unwrap(), NonZeroU16::new(8080).unwrap())
}

/// "Refused, it is final for every source": also after the camera of the re-check has had many
/// other credentials refused.
#[test]
fn a_refused_recheck_stays_final_after_many_other_refusals_of_its_camera() {
    guarded(true, || async {
        let mut broken = Vec::new();
        for vendor in VENDORS {
            let guard = guard_of_host();
            let mut rigs = Vec::new();
            let mut cameras = Vec::new();
            for name in ["checks", "third"] {
                let mut rig = vendor.rig_at(&guard, name, false);
                let mut camera = vendor.login(&mut rig, PASSWORD).await;
                camera.accept().await;
                rig.connected().await;
                rigs.push(rig);
                cameras.push(camera);
            }
            let mut first = vendor.rig_at(&guard, "first", false);
            vendor.login(&mut first, PASSWORD).await.refuse().await;
            // The re-check of "checks" is refused.
            drop(cameras.remove(0));
            rigs[0].lost().await;
            vendor.login(&mut rigs[0], PASSWORD).await.refuse().await;
            for n in 0..8 {
                let other = format!("other-{n}");
                rigs[0].store(USER, &other);
                vendor.login(&mut rigs[0], &other).await.refuse().await;
            }
            // "third" loses its connection: the login was refused twice, so it is not sent.
            drop(cameras);
            rigs[1].lost().await;
            let third = timeout(PERIOD * 8, vendor.login(&mut rigs[1], PASSWORD)).await;
            if let Ok(asked) = third {
                asked.refuse().await;
                broken.push(vendor);
            }
            for rig in rigs.into_iter().chain([first]) {
                rig.end().await;
            }
        }
        assert!(broken.is_empty(), "a third refused login: {broken:?}");
    });
}
