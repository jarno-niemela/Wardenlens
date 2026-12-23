//! Verifier test of #317, round 2: a random camera and a caller that drops calls at random, checked
//! against the login limits and the order of the items over four simulated hours per seed.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns"
)]

use std::sync::Mutex;
use std::time::Duration;

use wardenlens_core::events::{SignalSource as _, SignalState, SourceError, SourceItem};

use crate::rig::{Camera, NONCE, long, paused, rig};

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

#[derive(Default)]
struct Seen {
    /// When each login was read, and whether the camera sent a 200 for it.
    logins: Vec<(u64, bool)>,
    /// The level last pushed on the present connection, and when.
    pushed: Option<(bool, u64)>,
    /// How many calls had been cancelled when a 401 was sent.
    refused: Option<usize>,
    cancels: usize,
    signals: usize,
}

async fn hostile_camera(mut c: Camera, rng: &Mutex<Rng>, log: &Mutex<Seen>, now: impl Fn() -> u64) {
    let roll = |n| rng.lock().expect("lock").below(n);
    let Some((nonce, _)) = c.try_read().await else {
        return;
    };
    if roll(12) == 0 {
        return;
    }
    let reply = c.nonce_frame(nonce, NONCE);
    if tokio::io::AsyncWriteExt::write_all(&mut c.wire, &reply)
        .await
        .is_err()
    {
        return;
    }
    let Some((login, _)) = c.try_read().await else {
        return;
    };
    log.lock().expect("lock").logins.push((now(), false));
    match roll(20) {
        0..=6 => return,
        7..=9 => {
            // Silence, until the source gives up.
            while c.try_read().await.is_some() {}
            return;
        }
        10 if roll(6) == 0 => {
            let cancels = log.lock().expect("lock").cancels;
            log.lock().expect("lock").refused = Some(cancels);
            let refusal = long(1, 401, login.channel, login.tag, 0).to_bytes();
            let _ = tokio::io::AsyncWriteExt::write_all(&mut c.wire, &refusal).await;
            while c.try_read().await.is_some() {}
            return;
        }
        _ => {}
    }
    log.lock()
        .expect("lock")
        .logins
        .last_mut()
        .expect("a login")
        .1 = true;
    let ok = long(1, 200, login.channel, login.tag, 0).to_bytes();
    if tokio::io::AsyncWriteExt::write_all(&mut c.wire, &ok)
        .await
        .is_err()
    {
        return;
    }
    let Some((subscribe, _)) = c.try_read().await else {
        return;
    };
    let ok = long(31, 200, subscribe.channel, subscribe.tag, 0).to_bytes();
    if tokio::io::AsyncWriteExt::write_all(&mut c.wire, &ok)
        .await
        .is_err()
    {
        return;
    }
    for _ in 0..roll(30) {
        tokio::time::sleep(Duration::from_millis(1 + roll(20_000))).await;
        let on = roll(2) == 0;
        let push = c.push(&[(0, if on { "MD" } else { "none" }, "none")]);
        if tokio::io::AsyncWriteExt::write_all(&mut c.wire, &push)
            .await
            .is_err()
        {
            return;
        }
        log.lock().expect("lock").pushed = Some((on, now()));
    }
}

/// The two limits, from the camera's side. Returns how often the long wait applied.
fn check_bounds(seed: u64, logins: &[(u64, bool)]) -> usize {
    for five in logins.windows(5) {
        assert!(five[4].0 - five[0].0 >= 60_000, "seed {seed}: {five:?}");
    }
    let mut slowed = 0;
    for four in logins.windows(4) {
        if four[..3].iter().all(|l| !l.1) {
            slowed += 1;
            assert!(four[3].0 - four[2].0 >= 900_000, "seed {seed}: {four:?}");
        }
    }
    slowed
}

async fn random_run(seed: u64) -> (usize, usize, usize) {
    let rng = Mutex::new(Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
    let calls = Mutex::new(Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1));
    let log = Mutex::new(Seen::default());
    let mut r = rig();
    let (level, time) = (r.level, r.time.clone());
    let end = 4 * 3_600_000;
    let (src, cameras) = r.parts();
    let camera = async {
        loop {
            let wire = cameras.recv().await.expect("a connection");
            log.lock().expect("lock").pushed = None;
            hostile_camera(Camera::over(wire, level), &rng, &log, || time.ms()).await;
        }
    };
    let caller = async {
        let mut connected = false;
        let mut view: Option<bool> = None;
        while time.ms() < end {
            // Mostly patient, sometimes a call dropped after a moment.
            let kind = calls.lock().expect("lock").below(4);
            let patience = match kind {
                0 => calls.lock().expect("lock").below(50),
                1 => calls.lock().expect("lock").below(5_000),
                _ => 1_000_000,
            };
            let Ok(item) = tokio::time::timeout(Duration::from_millis(patience), src.next()).await
            else {
                let mut s = log.lock().expect("lock");
                s.cancels += 1;
                if let (true, Some((on, at))) = (connected, s.pushed)
                    && at < time.ms()
                {
                    assert_eq!(view, Some(on), "seed {seed}: a level was lost at {at}");
                }
                continue;
            };
            match item {
                Ok(SourceItem::Connected { .. }) => {
                    assert!(!connected, "seed {seed}: Connected twice");
                    connected = true;
                }
                Ok(SourceItem::Lost { .. }) => {
                    assert!(connected, "seed {seed}: Lost without Connected");
                    (connected, view) = (false, None);
                }
                Ok(SourceItem::Signal(s)) => {
                    assert!(connected, "seed {seed}: a signal while not connected");
                    let on = s.state == SignalState::Active;
                    assert_ne!(view, Some(on), "seed {seed}: a repeated level");
                    view = Some(on);
                    log.lock().expect("lock").signals += 1;
                }
                Ok(other) => unreachable!("{other:?}"),
                Err(e) => {
                    assert_eq!(e, SourceError::CredentialsRefused, "seed {seed}");
                    assert!(
                        log.lock().expect("lock").refused.is_some(),
                        "seed {seed}: no 401 sent"
                    );
                    let logins = log.lock().expect("lock").logins.len();
                    for _ in 0..50 {
                        assert_eq!(src.next().await, Err(e));
                    }
                    assert_eq!(log.lock().expect("lock").logins.len(), logins);
                    break;
                }
            }
        }
    };
    tokio::select! {
        biased;
        () = caller => {}
        () = camera => unreachable!(),
    }
    let s = log.lock().expect("lock");
    (s.logins.len(), check_bounds(seed, &s.logins), s.signals)
}

#[test]
fn no_mix_of_failures_and_cancelled_calls_breaks_the_login_bounds_or_the_order_of_items() {
    paused(async {
        let (mut logins, mut slowed, mut signals) = (0, 0, 0);
        for seed in 1..=8 {
            let (l, w, s) = random_run(seed).await;
            logins += l;
            slowed += w;
            signals += s;
        }
        // The generator reaches the branches it is about.
        assert!(logins > 200, "{logins} logins");
        assert!(slowed > 10, "{slowed} long waits");
        assert!(signals > 500, "{signals} signals");
    });
}
