//! Several cameras on one host and port, such as the channels of a recorder (#784): together they
//! send no more logins than one source may.

use tokio::time::{Instant, sleep};

use super::both::{Asked, VENDORS, Vendor};
use super::*;
use crate::test_support::cgi_peer;

const PERIOD: Duration = Duration::from_mins(15);
const CHANNELS: usize = 5;

/// What the host does with a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Accepts,
    Refuses,
    /// Closes the connection.
    Drops,
    Hangs,
}

/// How long the host takes to accept or refuse.
const THINKS: Duration = Duration::from_millis(100);

/// What the host has seen.
#[derive(Default)]
struct Seen {
    /// The channel and the time of every login.
    logins: Vec<(usize, Instant)>,
    connected: Vec<(usize, Instant)>,
    unanswered: usize,
    most_unanswered: usize,
}

/// `CHANNELS` sources on one host, and the host.
struct Site {
    seen: Arc<Mutex<Seen>>,
    tasks: Vec<JoinHandle<()>>,
}

fn guard_at(hosts: &Hosts, host: &str) -> Arc<Guard> {
    hosts.guard(&Host::new(host).unwrap(), NonZeroU16::new(8080).unwrap())
}

fn hosts() -> Hosts {
    Hosts::new(FingerprintKey::random().unwrap())
}

impl Site {
    /// `answer` is asked per channel, each of which has the login `password` says.
    fn start(
        vendor: Vendor,
        guard: &Arc<Guard>,
        answer: fn(usize) -> Answer,
        password: fn(usize) -> &'static str,
    ) -> Self {
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let channel = |channel: usize| {
            let rig = vendor.rig_at(guard, &format!("cam-{channel}"), false);
            rig.store(USER, password(channel));
            let (answer, password) = (answer(channel), password(channel));
            tokio::spawn(run_channel(
                vendor,
                rig,
                (channel, answer, password),
                Arc::clone(&seen),
            ))
        };
        let tasks = (0..CHANNELS).map(channel).collect();
        Self { seen, tasks }
    }

    fn logins(&self) -> Vec<(usize, Instant)> {
        self.seen.lock().unwrap().logins.clone()
    }

    fn connected(&self) -> Vec<usize> {
        let mut channels: Vec<_> = self.seen.lock().unwrap().connected.clone();
        channels.sort_unstable();
        channels.into_iter().map(|(c, _)| c).collect()
    }

    fn end(self) {
        for task in self.tasks {
            task.abort();
        }
    }
}

async fn run_channel(
    vendor: Vendor,
    mut rig: Rig,
    (channel, answer, password): (usize, Answer, &str),
    seen: Arc<Mutex<Seen>>,
) {
    let mut open = Vec::new();
    loop {
        let mut asked = vendor.login(&mut rig, password).await;
        {
            let mut seen = seen.lock().unwrap();
            seen.logins.push((channel, Instant::now()));
            seen.unanswered = seen.unanswered.saturating_add(1);
            seen.most_unanswered = seen.most_unanswered.max(seen.unanswered);
        }
        match answer {
            Answer::Accepts | Answer::Refuses => sleep(THINKS).await,
            // The driver gives up on it, or it is closed, before the next one is due.
            Answer::Drops | Answer::Hangs => {}
        }
        {
            let mut seen = seen.lock().unwrap();
            seen.unanswered = seen.unanswered.checked_sub(1).unwrap();
        }
        match answer {
            Answer::Accepts => {
                asked.accept().await;
                rig.connected().await;
                let now = Instant::now();
                seen.lock().unwrap().connected.push((channel, now));
                open.push(asked);
            }
            Answer::Refuses => asked.refuse().await,
            Answer::Drops => drop(asked),
            Answer::Hangs => open.push(asked),
        }
    }
}

fn same_login(_: usize) -> &'static str {
    PASSWORD
}

/// Acceptance: five channels with one wrong credential send it once. Each of the others says why
/// it does not, once.
#[test]
fn a_wrong_credential_of_five_channels_is_sent_once() {
    guarded(true, || async {
        for vendor in VENDORS {
            let log = ThreadLog::start();
            let site = Site::start(
                vendor,
                &guard_at(&hosts(), HOST),
                |_| Answer::Refuses,
                same_login,
            );
            sleep(Duration::from_hours(2)).await;
            assert_eq!(site.logins().len(), 1, "{vendor:?}");
            assert_eq!(log.matching(&["ERROR", "refused the login"]).len(), 1);
            let held = log.matching(&["WARN", "refused the same login", "refused_for=cam-"]);
            assert_eq!(held.len(), CHANNELS - 1, "{}", log.text());
            assert_eq!(log.text().lines().count(), CHANNELS, "{}", log.text());
            for private in [HOST, USER, PASSWORD] {
                assert!(!log.text().contains(private), "{private}");
            }
            site.end();
        }
    });
}

/// A sibling with another credential may try it: each once, one at a time. The refusals of the others
/// count for it, so from the driver's limit on it waits.
#[test]
fn different_wrong_credentials_are_each_sent_once_and_within_the_limit() {
    guarded(true, || async {
        for vendor in VENDORS {
            let password = |channel| ["pass-0", "pass-1", "pass-0", "pass-2", "pass-3"][channel];
            let site = Site::start(
                vendor,
                &guard_at(&hosts(), HOST),
                |_| Answer::Refuses,
                password,
            );
            sleep(Duration::from_hours(2)).await;
            let logins = site.logins();
            assert_eq!(logins.len(), 4, "{vendor:?}");
            assert_eq!(site.seen.lock().unwrap().most_unanswered, 1);
            for (n, pair) in logins.windows(2).enumerate() {
                let waits = pair[1].1 - pair[0].1 >= PERIOD;
                assert_eq!(waits, n + 1 >= vendor.quick(), "{vendor:?} {n}");
            }
            site.end();
        }
    });
}

/// The refusals of a camera do not slow the camera itself, whose next credential is another one,
/// but they slow a sibling with a credential of its own; an accepted login ends that.
#[test]
fn a_changed_credential_is_tried_at_once_and_its_refusals_slow_the_siblings() {
    guarded(true, || async {
        for (vendor, accepted) in VENDORS.into_iter().flat_map(|v| [(v, false), (v, true)]) {
            let guard = guard_at(&hosts(), HOST);
            let mut first = vendor.rig_at(&guard, "cam-0", false);
            for password in ["pass-1", "pass-2", "pass-3", "pass-4"] {
                first.store(USER, password);
                let start = Instant::now();
                vendor.login(&mut first, password).await.refuse().await;
                assert!(start.elapsed() <= Duration::from_secs(31), "{vendor:?}");
            }
            let mut second = vendor.rig_at(&guard, "cam-1", false);
            settle().await;
            let start = Instant::now();
            assert!(second.cameras.try_recv().is_err(), "it waits");
            if accepted {
                first.store(USER, "pass-5");
                let mut camera = vendor.login(&mut first, "pass-5").await;
                camera.accept().await;
                first.connected().await;
                drop(vendor.login(&mut second, PASSWORD).await);
                assert!(start.elapsed() <= Duration::from_secs(31), "{vendor:?}");
            } else {
                drop(vendor.login(&mut second, PASSWORD).await);
                assert_eq!(start.elapsed().as_secs(), PERIOD.as_secs());
            }
            first.end().await;
            second.end().await;
        }
    });
}

/// Five connected channels of one login.
async fn five_connected(vendor: Vendor, guard: &Arc<Guard>) -> (Vec<Rig>, Vec<Peers>) {
    let (mut rigs, mut open) = (Vec::new(), Vec::new());
    for channel in 0..CHANNELS {
        let mut rig = vendor.rig_at(guard, &format!("cam-{channel}"), false);
        let mut camera = vendor.login(&mut rig, PASSWORD).await;
        camera.accept().await;
        rig.connected().await;
        rigs.push(rig);
        open.push(camera);
    }
    (rigs, open)
}

type Peers = Asked<DuplexStream>;

/// The next login that any of the sources sends within six hours.
async fn next_login(
    vendor: Vendor,
    rigs: &mut [Rig],
    password: &str,
) -> Option<(usize, Instant, Peers)> {
    for _ in 0..6 * 60 * 60 {
        for (channel, rig) in rigs.iter_mut().enumerate() {
            if let Ok(wire) = rig.cameras.try_recv() {
                let asked = vendor.login_on(wire, rig, password).await;
                return Some((channel, Instant::now(), asked));
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
    None
}

/// The gap between two logins that wait for each other: 15 minutes, and at most the longest retry
/// delay more.
fn one_period(from: Instant, to: Instant) -> bool {
    let gap = to.duration_since(from);
    gap >= PERIOD && gap.saturating_sub(PERIOD) <= Duration::from_secs(32)
}

/// Acceptance: the password of a recorder with five connected channels is changed. That costs two
/// refused logins, 15 minutes apart, whether the channels lose their connections together or one
/// by one, and nothing more until the stored credential changes.
#[test]
fn a_changed_password_of_five_connected_channels_costs_two_refused_logins() {
    guarded(true, || async {
        for (vendor, together) in VENDORS.into_iter().flat_map(|v| [(v, true), (v, false)]) {
            let (mut rigs, mut open) = five_connected(vendor, &guard_at(&hosts(), HOST)).await;
            open.truncate(if together { 0 } else { CHANNELS - 1 });
            let (first, at, asked) = next_login(vendor, &mut rigs, PASSWORD).await.unwrap();
            asked.refuse().await;
            open.truncate(1);
            let (second, again, asked) = next_login(vendor, &mut rigs, PASSWORD).await.unwrap();
            asked.refuse().await;
            open.clear();
            assert_ne!(first, second);
            assert!(one_period(at, again), "{vendor:?}: {:?}", again - at);
            let third = next_login(vendor, &mut rigs, PASSWORD).await;
            assert!(third.is_none(), "{vendor:?} {together}");
            for rig in &mut rigs {
                rig.store(USER, "pass-2");
                rig.lost().await;
            }
            for _ in 0..CHANNELS {
                let next = next_login(vendor, &mut rigs, "pass-2").await;
                let (channel, _, mut camera) = next.unwrap();
                camera.accept().await;
                rigs[channel].connected().await;
                open.push(camera);
            }
            for rig in rigs {
                rig.end().await;
            }
        }
    });
}

/// When the login that finds out whether the host still refuses gets no answer, the next camera
/// that had it accepted tries, after another 15 minutes; each of them once.
#[test]
fn a_recheck_without_an_answer_leaves_one_to_each_other_connected_channel() {
    guarded(true, || async {
        for vendor in VENDORS {
            let (mut rigs, open) = five_connected(vendor, &guard_at(&hosts(), HOST)).await;
            drop(open);
            let (channel, mut last, asked) = next_login(vendor, &mut rigs, PASSWORD).await.unwrap();
            asked.refuse().await;
            let mut tried = vec![channel];
            while let Some((channel, at, asked)) = next_login(vendor, &mut rigs, PASSWORD).await {
                assert!(one_period(last, at), "{vendor:?}: {:?}", at - last);
                drop(asked);
                last = at;
                tried.push(channel);
            }
            tried.sort_unstable();
            assert_eq!(tried, [0, 1, 2, 3, 4], "{vendor:?}");
            for rig in rigs {
                rig.end().await;
            }
        }
    });
}

/// Acceptance: five channels that get no answer send as many quick logins together as one source
/// may, then one per 15 minutes, and every channel has its turn.
#[test]
fn five_channels_without_an_answer_stay_within_the_limit_of_one() {
    guarded(true, || async {
        for (vendor, answer) in VENDORS.into_iter().flat_map(|v| {
            let hangs: fn(usize) -> Answer = |_| Answer::Hangs;
            let drops: fn(usize) -> Answer = |_| Answer::Drops;
            [(v, hangs), (v, drops)]
        }) {
            let site = Site::start(vendor, &guard_at(&hosts(), HOST), answer, same_login);
            sleep(Duration::from_hours(3)).await;
            let logins = site.logins();
            let quick = vendor.quick();
            let start = logins[0].1;
            assert!(logins[quick - 1].1 - start < Duration::from_mins(1));
            for pair in logins[quick - 1..].windows(2) {
                let gap = pair[1].1 - pair[0].1;
                assert!(gap >= PERIOD, "{vendor:?} {:?}: {gap:?}", answer(0));
                assert!(gap <= PERIOD + Duration::from_secs(40), "{gap:?}");
            }
            let channels: std::collections::BTreeSet<_> = logins.iter().map(|(c, _)| c).collect();
            assert_eq!(channels.len(), CHANNELS, "{vendor:?}");
            site.end();
        }
    });
}

/// Acceptance: with the right credential all five are connected at once, one login after the other.
#[test]
fn five_channels_with_the_right_credential_connect_one_after_the_other() {
    guarded(true, || async {
        for vendor in VENDORS {
            let site = Site::start(
                vendor,
                &guard_at(&hosts(), HOST),
                |_| Answer::Accepts,
                same_login,
            );
            sleep(Duration::from_secs(1)).await;
            assert_eq!(site.connected(), [0, 1, 2, 3, 4], "{vendor:?}");
            assert_eq!(site.logins().len(), CHANNELS);
            assert_eq!(site.seen.lock().unwrap().most_unanswered, 1);
            site.end();
        }
    });
}

/// Acceptance: one channel that never gets an answer holds the others up for the driver's reply
/// timeout when they connect for the first time, and its later attempts do not take them down.
#[test]
fn a_hanging_channel_holds_the_others_up_for_one_reply_timeout() {
    guarded(true, || async {
        for (vendor, timeout) in [
            (Vendor::Baichuan, wardenlens_baichuan::REPLY_TIMEOUT),
            (Vendor::Dahua, wardenlens_dahua::RESPONSE_TIMEOUT),
        ] {
            let answer = |c| {
                if c == 0 {
                    Answer::Hangs
                } else {
                    Answer::Accepts
                }
            };
            let site = Site::start(vendor, &guard_at(&hosts(), HOST), answer, same_login);
            sleep(Duration::from_millis(timeout.as_millis()) + Duration::from_secs(1)).await;
            assert_eq!(site.logins()[0].0, 0, "the first one hangs");
            assert_eq!(site.connected(), [1, 2, 3, 4], "{vendor:?}");
            sleep(Duration::from_hours(1)).await;
            assert_eq!(site.connected(), [1, 2, 3, 4]);
            assert!(site.logins().iter().filter(|(c, _)| *c == 0).count() > 2);
            site.end();
        }
    });
}

/// An accepted login ends the wait of the whole host.
#[test]
fn an_accepted_login_lets_the_others_go_on_without_a_wait() {
    guarded(true, || async {
        for vendor in VENDORS {
            let guard = guard_at(&hosts(), HOST);
            let mut rigs: Vec<Rig> = Vec::new();
            for channel in 0..CHANNELS {
                rigs.push(vendor.rig_at(&guard, &format!("cam-{channel}"), false));
                settle().await;
            }
            for rig in &mut rigs[..vendor.quick()] {
                drop(vendor.login(rig, PASSWORD).await);
            }
            let start = Instant::now();
            // The sources that were not tried yet go first, in the order they asked.
            let next = vendor.quick();
            let mut camera = vendor.login(&mut rigs[next], PASSWORD).await;
            assert!(start.elapsed() >= PERIOD, "{vendor:?}");
            camera.accept().await;
            rigs[next].connected().await;
            let start = Instant::now();
            let mut open = vec![camera];
            for channel in (next + 1..CHANNELS).chain(0..next) {
                let mut camera = vendor.login(&mut rigs[channel], PASSWORD).await;
                camera.accept().await;
                rigs[channel].connected().await;
                open.push(camera);
            }
            assert!(start.elapsed() < Duration::from_secs(1), "{vendor:?}");
            for rig in rigs {
                rig.end().await;
            }
        }
    });
}

/// Acceptance: neither the wait nor the refusal of one host reaches another one.
#[test]
fn two_hosts_do_not_affect_each_other() {
    guarded(true, || async {
        for (vendor, answer) in VENDORS.into_iter().flat_map(|v| {
            let hangs: fn(usize) -> Answer = |_| Answer::Hangs;
            let refuses: fn(usize) -> Answer = |_| Answer::Refuses;
            [(v, hangs), (v, refuses)]
        }) {
            let hosts = hosts();
            let bad = Site::start(vendor, &guard_at(&hosts, HOST), answer, same_login);
            settle().await;
            let good = guard_at(&hosts, "192.0.2.78");
            let good = Site::start(vendor, &good, |_| Answer::Accepts, same_login);
            sleep(Duration::from_secs(1)).await;
            assert_eq!(good.connected(), [0, 1, 2, 3, 4], "{vendor:?}");
            assert_eq!(bad.connected(), [0; 0]);
            bad.end();
            good.end();
        }
    });
}

#[derive(Debug, Clone, Copy)]
enum End {
    Stopped,
    Dropped,
    Panicked,
}

/// Acceptance: a sibling that is stopped, dropped or panics while it has the turn gives it up at
/// once, and a login it had sent stays counted.
#[test]
fn a_sibling_that_ends_frees_its_turn() {
    guarded(true, || async {
        for (vendor, end) in VENDORS
            .into_iter()
            .flat_map(|v| [(v, End::Stopped), (v, End::Dropped), (v, End::Panicked)])
        {
            let log = ThreadLog::start();
            let guard = guard_at(&hosts(), HOST);
            let mut first = vendor.rig_at(&guard, "cam-0", false);
            first
                .panics
                .store(matches!(end, End::Panicked), Ordering::SeqCst);
            let mut asked = None;
            if matches!(end, End::Panicked) {
                settle().await;
                assert!(first.task.is_finished(), "{vendor:?}");
            } else {
                asked = Some(vendor.login(&mut first, PASSWORD).await);
            }
            let mut second = vendor.rig_at(&guard, "cam-1", false);
            settle().await;
            let start = Instant::now();
            match end {
                End::Stopped => first.end().await,
                End::Dropped => first.task.abort(),
                End::Panicked => assert!(first.task.await.unwrap_err().is_panic()),
            }
            drop(vendor.login(&mut second, PASSWORD).await);
            assert_eq!(start.elapsed(), Duration::ZERO, "{vendor:?} {end:?}");
            settle().await;
            let counted = log.matching(&["camera=cam-1", "unconfirmed_logins=2 "]);
            assert_eq!(counted.len(), 1, "{vendor:?} {end:?}: {}", log.text());
            drop(asked);
            second.end().await;
        }
    });
}

/// A source that waits for its turn, or for the 15 minutes of the host, is stopped at once, and the
/// next one still gets the turn.
#[test]
fn a_stop_does_not_wait_for_the_turn() {
    guarded(true, || async {
        for (vendor, slowed) in VENDORS.into_iter().flat_map(|v| [(v, false), (v, true)]) {
            let guard = guard_at(&hosts(), HOST);
            let mut first = vendor.rig_at(&guard, "cam-0", false);
            let mut asked = vendor.login(&mut first, PASSWORD).await;
            if slowed {
                for _ in 1..vendor.quick() {
                    drop(asked);
                    asked = vendor.login(&mut first, PASSWORD).await;
                }
                drop(asked);
                asked = {
                    settle().await;
                    let mut other = vendor.rig_at(&guard, "cam-2", false);
                    settle().await;
                    assert!(other.cameras.try_recv().is_err(), "it waits");
                    let start = Instant::now();
                    other.end().await;
                    assert_eq!(start.elapsed(), Duration::ZERO);
                    vendor.login(&mut first, PASSWORD).await
                };
            }
            let mut waiting = vendor.rig_at(&guard, "cam-1", false);
            settle().await;
            assert!(waiting.cameras.try_recv().is_err(), "{vendor:?}");
            let start = Instant::now();
            waiting.end().await;
            assert_eq!(start.elapsed(), Duration::ZERO, "{vendor:?} {slowed}");
            asked.accept().await;
            first.connected().await;
            let mut third = vendor.rig_at(&guard, "cam-3", false);
            drop(vendor.login(&mut third, PASSWORD).await);
            assert!(start.elapsed() < Duration::from_secs(1));
            first.end().await;
            third.end().await;
        }
    });
}

/// A login of one camera that is accepted does not free the credential that was refused before for
/// the others: they still have it.
#[test]
fn a_sibling_keeps_a_refused_credential_back_after_another_one_was_fixed() {
    guarded(true, || async {
        for vendor in VENDORS {
            let guard = guard_at(&hosts(), HOST);
            let mut first = vendor.rig_at(&guard, "cam-0", false);
            let mut second = vendor.rig_at(&guard, "cam-1", false);
            vendor.login(&mut first, PASSWORD).await.refuse().await;
            first.store(USER, "pass-2");
            let mut camera = vendor.login(&mut first, "pass-2").await;
            camera.accept().await;
            first.connected().await;
            let reads = second.reads();
            sleep(Duration::from_mins(5)).await;
            assert!(second.reads() > reads + 5, "it looks for a change");
            assert_eq!(second.dials(), 0, "{vendor:?}");
            second.store(USER, "pass-2");
            let mut other = vendor.login(&mut second, "pass-2").await;
            other.accept().await;
            second.connected().await;
            first.end().await;
            second.end().await;
        }
    });
}

/// The second login of an attempt, the answer to a stale nonce, counts for the host as well: with
/// one lost login before, of a sibling or of a driver that a denial has replaced, it is not sent.
/// Alone, a source sends it as its driver does.
#[test]
fn the_answer_to_a_stale_nonce_stays_within_the_limit_of_the_host() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Before {
        Nothing,
        Sibling,
        Denial,
    }
    guarded(true, || async {
        for before in [Before::Nothing, Before::Sibling, Before::Denial] {
            let vendor = Vendor::Dahua;
            let log = ThreadLog::start();
            let guard = guard_at(&hosts(), HOST);
            let mut rig = vendor.rig_at(&guard, "cam-0", false);
            match before {
                Before::Nothing => {}
                Before::Sibling => {
                    let mut sibling = vendor.rig_at(&guard, "cam-1", false);
                    drop(vendor.login(&mut rig, PASSWORD).await);
                    std::mem::swap(&mut rig, &mut sibling);
                    settle().await;
                    sibling.task.abort();
                }
                Before::Denial => {
                    drop(vendor.login(&mut rig, PASSWORD).await);
                    rig.one_denial().await;
                }
            }
            let Asked::Dahua(mut camera) = vendor.login(&mut rig, PASSWORD).await else {
                panic!("a Dahua camera");
            };
            camera.call_stale().await;
            let sent = camera.login_or_close(USER, PASSWORD).await;
            assert_eq!(sent, before == Before::Nothing, "{before:?}");
            drop(camera);
            settle().await;
            let dials = rig.dials();
            sleep(Duration::from_secs(15 * 60 - 1)).await;
            assert_eq!(rig.dials(), dials, "{before:?}: the next one waits");
            let count = log.matching(&["unconfirmed_logins=2 ", "waits 15 minutes"]);
            assert_eq!(count.len(), 1, "{before:?}: {}", log.text());
            rig.end().await;
        }
    });
}

/// A connection for which the camera asked no login (the Dahua driver starts without one) says
/// nothing about the earlier logins: neither the count nor a refusal is over.
#[test]
fn a_connection_without_a_login_does_not_reset_the_count() {
    guarded(true, || async {
        let vendor = Vendor::Dahua;
        let guard = guard_at(&hosts(), HOST);
        let mut first = vendor.rig_at(&guard, "cam-0", false);
        vendor.login(&mut first, PASSWORD).await.refuse().await;
        let mut second = vendor.rig_at(&guard, "cam-1", false);
        second.store(USER, "pass-2");
        drop(vendor.login(&mut second, "pass-2").await);
        first.store(USER, "pass-2");
        let mut open = cgi_peer::Peer::new(first.cameras.recv().await.unwrap());
        open.read().await.unwrap();
        open.accept().await;
        first.connected().await;
        first.store(USER, PASSWORD);
        drop(open);
        let dials = first.dials();
        drop(vendor.login(&mut second, "pass-2").await);
        let start = Instant::now();
        drop(vendor.login(&mut second, "pass-2").await);
        assert!(start.elapsed() >= PERIOD, "{:?}", start.elapsed());
        assert_eq!(first.dials(), dials, "still refused");
        first.end().await;
        second.end().await;
    });
}

/// A login that the camera accepts ends the count even if the source does not connect then.
#[test]
fn an_accepted_login_without_a_subscription_ends_the_count() {
    guarded(true, || async {
        let log = ThreadLog::start();
        let mut rig = rig(false);
        let mut camera = rig.camera(AES, PASSWORD).await;
        camera.login_of(USER, PASSWORD).await;
        drop(camera);
        let mut camera = rig.camera(AES, PASSWORD).await;
        let login = camera.login_of(USER, PASSWORD).await;
        camera.accept_login(login).await;
        drop(camera);
        for _ in 0..2 {
            let mut camera = rig.camera(AES, PASSWORD).await;
            camera.login_of(USER, PASSWORD).await;
            drop(camera);
        }
        settle().await;
        assert_eq!(log.matching(&["unconfirmed_logins=1 "]).len(), 2);
        assert_eq!(log.matching(&["unconfirmed_logins=2 "]).len(), 1);
        rig.end().await;
    });
}

/// The credential is read when the turn has come, so one that was changed during the wait is used.
#[test]
fn a_credential_changed_during_the_wait_for_the_turn_is_the_one_sent() {
    guarded(true, || async {
        for vendor in VENDORS {
            let guard = guard_at(&hosts(), HOST);
            let mut first = vendor.rig_at(&guard, "cam-0", false);
            let asked = vendor.login(&mut first, PASSWORD).await;
            let mut second = vendor.rig_at(&guard, "cam-1", false);
            settle().await;
            assert_eq!(second.reads(), 0, "{vendor:?}");
            second.store(USER, "pass-2");
            drop(asked);
            let mut camera = vendor.login(&mut second, "pass-2").await;
            camera.accept().await;
            second.connected().await;
            first.end().await;
            second.end().await;
        }
    });
}
