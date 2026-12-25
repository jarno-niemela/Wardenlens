//! Adversarial tests, round 2 (#784): the choice of the next source, and the re-check.

#![expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small counts and on times of the paused clock"
)]

use std::collections::HashMap;

use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::super::lookup::LOOKUP_WAIT;
use super::adv_784::{dead, up};
use super::both::{Asked, VENDORS, Vendor};
use super::*;

const PERIOD: Duration = Duration::from_mins(15);

/// ADR 0012 5.4: one attempt of each sibling and the camera's own retry delay. An attempt here is
/// 10 seconds at most.
fn limit(siblings: usize) -> Duration {
    Duration::from_secs(10) * u32::try_from(siblings).unwrap() + Duration::from_secs(31)
}

/// As [`limit`], where the siblings connect, so that priority attempts come in between.
fn limit_with_priority(siblings: usize) -> Duration {
    limit(3 * siblings + 2)
}

fn guard_of_host() -> Arc<Guard> {
    Hosts::new(FingerprintKey::random().unwrap())
        .guard(&Host::new(HOST).unwrap(), NonZeroU16::new(8080).unwrap())
}

/// A Baichuan channel whose logins are all accepted and whose subscriptions never get an answer;
/// with `connects`, the first one does.
async fn no_subscription(
    guard: &Arc<Guard>,
    n: usize,
    connects: bool,
    stop: &wardenlens_ingest::CancelToken,
) {
    let mut rig = Vendor::Baichuan.rig_at(guard, &format!("mute-{n}"), false);
    if connects {
        let mut camera = Vendor::Baichuan.login(&mut rig, PASSWORD).await;
        camera.accept().await;
        rig.connected().await;
        drop(camera);
        rig.lost().await;
    }
    let stop = stop.clone();
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            tokio::select! {
                () = stop.cancelled() => return rig.end().await,
                asked = Vendor::Baichuan.login(&mut rig, PASSWORD) => {
                    let Asked::Baichuan(mut peer, login) = asked else { unreachable!() };
                    peer.accept_login(login).await;
                    open.push(peer);
                }
            }
        }
    });
}

/// How long a camera is without a further attempt after ONE login of it got no answer, next to
/// `n` siblings whose logins are accepted. `None`: more than two hours.
async fn after_one_lost_answer(n: usize, connected_before: bool) -> Option<Duration> {
    let guard = guard_of_host();
    let stop = wardenlens_ingest::CancelToken::new();
    let mut good = Vendor::Baichuan.rig_at(&guard, "good", false);
    let mut camera = Vendor::Baichuan.login(&mut good, PASSWORD).await;
    camera.accept().await;
    good.connected().await;
    for n in 0..n {
        no_subscription(&guard, n, connected_before, &stop).await;
    }
    settle().await;
    drop(camera);
    good.lost().await;
    drop(Vendor::Baichuan.login(&mut good, PASSWORD).await);
    let start = Instant::now();
    let next = timeout(
        Duration::from_hours(2),
        Vendor::Baichuan.login(&mut good, PASSWORD),
    )
    .await;
    let took = next.is_ok().then(|| start.elapsed());
    stop.cancel();
    settle().await;
    good.end().await;
    took
}

/// Nobody has to wait for the host here: every sibling login is accepted. A camera whose one login
/// got no answer is tried again after its retry delay and one attempt of each sibling.
#[test]
fn siblings_without_a_subscription_do_not_starve_a_camera_that_lost_one_answer() {
    guarded(true, || async {
        let mut late = Vec::new();
        for connected_before in [false, true] {
            for n in [1, 2, 3, 4, 6, 8, 15] {
                let took = after_one_lost_answer(n, connected_before).await;
                if took.is_none_or(|t| t > limit_with_priority(n)) {
                    late.push((connected_before, n, took));
                }
            }
        }
        assert!(late.is_empty(), "{late:?}");
    });
}

/// The same for a camera that is started later and has never been tried.
#[test]
fn siblings_without_a_subscription_do_not_starve_a_new_camera() {
    guarded(true, || async {
        let mut late = Vec::new();
        for n in [1, 2, 3, 4, 6, 8, 15] {
            let guard = guard_of_host();
            let stop = wardenlens_ingest::CancelToken::new();
            for n in 0..n {
                no_subscription(&guard, n, true, &stop).await;
            }
            sleep(Duration::from_mins(5)).await;
            let start = Instant::now();
            let mut good = Vendor::Baichuan.rig_at(&guard, "good", false);
            let next = timeout(
                Duration::from_hours(2),
                Vendor::Baichuan.login(&mut good, PASSWORD),
            )
            .await;
            let took = next.is_ok().then(|| start.elapsed());
            if took.is_none_or(|t| t > limit_with_priority(n)) {
                late.push((n, took));
            }
            drop(next);
            stop.cancel();
            settle().await;
            good.end().await;
        }
        assert!(late.is_empty(), "{late:?}");
    });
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

/// Siblings that hang before the login, next to a camera whose one login got no answer.
#[test]
fn siblings_that_hang_before_the_login_do_not_starve_a_camera_that_lost_one_answer() {
    guarded(true, || async {
        let mut late = Vec::new();
        for vendor in VENDORS {
            for n in [1, 3, 5, 8] {
                let guard = guard_of_host();
                let mut good = vendor.rig_at(&guard, "good", false);
                // Never read from: their connections stay open and silent.
                let mut silent = Vec::new();
                drop(vendor.login(&mut good, PASSWORD).await);
                for n in 0..n {
                    silent.push(vendor.rig_at(&guard, &format!("silent-{n}"), false));
                }
                let start = Instant::now();
                let next = timeout(Duration::from_hours(2), good.cameras.recv()).await;
                let took = next.is_ok().then(|| start.elapsed());
                if took.is_none_or(|t| t > limit(n)) {
                    late.push((vendor, n, took));
                }
                drop(next);
                for rig in silent {
                    rig.end().await;
                }
                good.end().await;
            }
        }
        assert!(late.is_empty(), "{late:?}");
    });
}

/// A host with `n` siblings that are up to `behave`, which gets the rig of each and its number.
fn siblings<F>(
    vendor: Vendor,
    guard: &Arc<Guard>,
    n: usize,
    behave: impl Fn(usize, Rig) -> F,
) -> Vec<JoinHandle<()>>
where
    F: Future<Output = ()> + Send + 'static,
{
    (0..n)
        .map(|n| {
            let rig = vendor.rig_at(guard, &format!("sibling-{n}"), false);
            tokio::spawn(behave(n, rig))
        })
        .collect()
}

/// The next login of a sibling is accepted after `thinks`, and its connection drops at once.
async fn flap(vendor: Vendor, rig: &mut Rig, thinks: Duration) {
    let mut asked = vendor.login(rig, PASSWORD).await;
    sleep(thinks).await;
    asked.accept().await;
    rig.connected().await;
    drop(asked);
    rig.lost().await;
}

/// Siblings that connect and drop again and again keep their priority, and with slow logins one of
/// them always waits. A new camera has its turn all the same.
#[test]
fn siblings_that_connect_and_drop_do_not_starve_a_new_camera() {
    guarded(true, || async {
        for (vendor, (n, thinks)) in VENDORS
            .into_iter()
            .flat_map(|v| [(4, 0), (5, 9), (8, 9), (15, 3)].map(|c| (v, c)))
        {
            let guard = guard_of_host();
            let thinks = Duration::from_secs(thinks);
            let tasks = siblings(vendor, &guard, n, |_, mut rig| async move {
                loop {
                    flap(vendor, &mut rig, thinks).await;
                }
            });
            sleep(Duration::from_mins(5)).await;
            let mut good = vendor.rig_at(&guard, "good", false);
            let next = timeout(limit_with_priority(n), good.cameras.recv()).await;
            assert!(next.is_ok(), "{vendor:?}, {n} siblings, {thinks:?}");
            for task in tasks {
                task.abort();
            }
            good.end().await;
        }
    });
}

/// Siblings that take turns to connect and to get no answer, so that each renews its priority and
/// uses it only while the host waits: the worst case for a camera without.
#[test]
fn siblings_that_connect_every_other_time_do_not_starve_a_new_camera() {
    guarded(true, || async {
        for vendor in VENDORS {
            let quick = vendor.quick();
            let guard = guard_of_host();
            let logins = Arc::new(AtomicUsize::new(0));
            let tasks = siblings(vendor, &guard, 3 * quick, |_, mut rig| {
                let logins = Arc::clone(&logins);
                async move {
                    flap(vendor, &mut rig, Duration::ZERO).await;
                    sleep(Duration::from_secs(1)).await;
                    loop {
                        let mut asked = vendor.login(&mut rig, PASSWORD).await;
                        let login = logins.fetch_add(1, Ordering::SeqCst);
                        sleep(Duration::from_secs(8)).await;
                        // As many connect as get no answer, and then the host waits.
                        if login % (2 * quick) < quick {
                            asked.accept().await;
                            rig.connected().await;
                            drop(asked);
                            rig.lost().await;
                        }
                    }
                }
            });
            // Long enough that the first connections of all are more than one wait ago.
            sleep(PERIOD * 4).await;
            let mut good = vendor.rig_at(&guard, "good", false);
            let before = logins.load(Ordering::SeqCst);
            let next = timeout(PERIOD * 20, good.cameras.recv()).await;
            let before = logins.load(Ordering::SeqCst) - before;
            assert!(next.is_ok(), "{vendor:?}: {before} logins");
            assert!(before <= 3 * (3 * quick) + 3, "{vendor:?}: {before} logins");
            for task in tasks {
                task.abort();
            }
            good.end().await;
        }
    });
}

/// A connected camera loses its connection next to siblings that never answer, and then its own
/// login gets no answer either: the next one is due after one wait of the host, however many there
/// are.
#[test]
fn a_lost_answer_of_a_connected_camera_costs_one_wait() {
    guarded(true, || async {
        for (vendor, n) in VENDORS
            .into_iter()
            .flat_map(|v| [0, 1, 4, 15].map(|n| (v, n)))
        {
            let guard = guard_of_host();
            let stop = wardenlens_ingest::CancelToken::new();
            let mut good = vendor.rig_at(&guard, "good", false);
            let mut camera = vendor.login(&mut good, PASSWORD).await;
            camera.accept().await;
            good.connected().await;
            for n in 0..n {
                dead(vendor, &guard, n, &stop);
            }
            up(&mut good, &mut camera, PERIOD * 8).await;
            drop(camera);
            good.lost().await;
            let start = Instant::now();
            drop(vendor.login(&mut good, PASSWORD).await);
            // The retry delay, the attempt under way and the wait.
            let first = start.elapsed();
            assert!(first <= PERIOD + Duration::from_secs(14), "{n}: {first:?}");
            let start = Instant::now();
            let mut camera = vendor.login(&mut good, PASSWORD).await;
            let second = start.elapsed();
            if n == 0 {
                assert!(second < Duration::from_secs(10), "{vendor:?}: {second:?}");
            } else {
                assert_eq!(second.as_secs(), PERIOD.as_secs(), "{vendor:?}, {n} dead");
            }
            camera.accept().await;
            good.connected().await;
            stop.cancel();
            settle().await;
            good.end().await;
        }
    });
}

/// Siblings without a usable credential make no attempt, so they stay the oldest in line, while the
/// lookup of each holds the turn for as long as it may take. They do not keep a camera that has a
/// credential, and has been tried, from its turn.
#[test]
fn siblings_without_a_credential_do_not_starve_a_camera_that_has_one() {
    guarded(true, || async {
        for (vendor, n) in VENDORS.into_iter().flat_map(|v| [1, 8, 15].map(|n| (v, n))) {
            let takes = LOOKUP_WAIT.checked_sub(Duration::from_millis(1)).unwrap();
            let guard = guard_of_host();
            let mut good = vendor.rig_at(&guard, "good", false);
            drop(vendor.login(&mut good, PASSWORD).await);
            let rigs: Vec<_> = (0..n)
                .map(|n| {
                    let rig = vendor.rig_at(&guard, &format!("empty-{n}"), false);
                    *rig.stored.login.lock().unwrap() = None;
                    *rig.stored.takes.lock().unwrap() = takes;
                    rig
                })
                .collect();
            let next = timeout(Duration::from_hours(1), good.cameras.recv());
            let start = Instant::now();
            assert!(next.await.is_ok(), "{vendor:?}, {n} siblings");
            // The retry delay, one lookup of each and the one under way.
            let most = Duration::from_secs(4) + takes * u32::try_from(n + 1).unwrap();
            assert!(start.elapsed() <= most, "{n}: {:?}", start.elapsed());
            for rig in rigs {
                assert_eq!(rig.dials(), 0);
                rig.end().await;
            }
            good.end().await;
        }
    });
}

/// What a camera of the random test does with its next connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Does {
    /// No connection can be made. Always, for its camera.
    IsDown,
    /// Its login cannot be read. Always, for its camera.
    HasNoCredential,
    SaysNothing,
    /// The login is accepted and the subscription is not answered (Baichuan; Dahua has none).
    AcceptsOnly,
    NoAnswer,
    HangsUp,
    ConnectsAndDrops,
    StaysUp,
}

const IN_BAND: [Does; 6] = [
    Does::SaysNothing,
    Does::AcceptsOnly,
    Does::NoAnswer,
    Does::HangsUp,
    Does::ConnectsAndDrops,
    Does::StaysUp,
];

/// What the watcher of the random test hears of a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heard {
    /// An attempt began.
    Attempt,
    /// It is connected.
    Up,
    /// It is not any more.
    Lost,
    /// It has just done this.
    Did(Does),
}

/// `always` or, without it, each time something else.
async fn behave(
    vendor: Vendor,
    mut rig: Rig,
    always: Option<Does>,
    mut random: SplitMixJitter,
    tell: impl Fn(Heard),
) {
    let mut open = Vec::new();
    let mut silent = Vec::new();
    loop {
        let any = usize::try_from(random.next_u64() % 6).unwrap();
        let does = always.unwrap_or(IN_BAND[any]);
        if matches!(does, Does::IsDown | Does::HasNoCredential) {
            return pending().await;
        }
        if does == Does::SaysNothing {
            silent.push(rig.cameras.recv().await.unwrap());
            tell(Heard::Did(does));
            continue;
        }
        let mut asked = vendor.login(&mut rig, PASSWORD).await;
        sleep(Duration::from_millis(random.next_u64() % 9_000)).await;
        match (does, asked) {
            (Does::AcceptsOnly, Asked::Baichuan(mut peer, login)) => {
                peer.accept_login(login).await;
                open.push(Asked::Baichuan(peer, login));
            }
            (Does::AcceptsOnly | Does::NoAnswer, peer) => open.push(peer),
            (Does::ConnectsAndDrops | Does::StaysUp, peer) => {
                asked = peer;
                asked.accept().await;
                rig.connected().await;
                tell(Heard::Up);
                if does == Does::StaysUp {
                    let time = Duration::from_secs(random.next_u64() % 900);
                    up(&mut rig, &mut asked, time).await;
                }
                drop(asked);
                rig.lost().await;
                tell(Heard::Lost);
            }
            (_, peer) => drop(peer),
        }
        tell(Heard::Did(does));
    }
}

/// The longest time from the start of an attempt until its camera asks for the next one: the driver
/// holds itself back for 15 minutes after its own unanswered logins, whatever its siblings do. The
/// attempt takes 20 seconds and the retry delay 30 at most.
const IN_LINE: Duration = Duration::from_mins(16);

/// What the watcher knows of one camera.
struct Camera {
    attempts: bool,
    /// When its latest attempt began or its connection ended; `None` while it is connected.
    since: Option<Instant>,
    /// Attempts of the others while it surely waited.
    passed: usize,
}

/// Hours of cameras that fail in every way there is. From [`IN_LINE`] after its latest attempt or
/// connection on a camera surely stands in line. From then on it sees no more attempts of N others
/// than the 3N + 2 of ADR 0012 5.4 and the one under way, and in no more time than those take with a
/// wait before each.
#[test]
fn whatever_the_siblings_do_every_camera_has_its_turn_within_the_bound() {
    guarded(true, || async {
        let mut most = 0;
        for vendor in VENDORS {
            let mut did: HashMap<Does, usize> = HashMap::new();
            for seed in 0..6 {
                most = most.max(watch(vendor, seed, &mut did).await);
            }
            for does in IN_BAND.into_iter().chain([Does::IsDown]) {
                let times = did.get(&does).copied().unwrap_or_default();
                assert!(times >= 20, "{vendor:?}, {does:?}: {did:?}");
            }
            assert!(did.contains_key(&Does::HasNoCredential), "{did:?}");
        }
        assert!(most >= 5, "{most}: nobody had to wait");
    });
}

/// When, which camera and what.
type News = (Instant, usize, Heard);

/// Starts camera `id` of the random test, which does always the same or each time something else.
/// Returns whether it makes attempts, and how to end it.
fn start(
    (vendor, guard, id): (Vendor, &Arc<Guard>, usize),
    random: &mut SplitMixJitter,
    news: mpsc::UnboundedSender<News>,
) -> (bool, wardenlens_ingest::CancelToken, JoinHandle<()>) {
    let kind = usize::try_from(random.next_u64() % 12).unwrap();
    let always = match kind {
        0..6 => Some(IN_BAND[kind]),
        6 => Some(Does::IsDown),
        7 => Some(Does::HasNoCredential),
        _ => None,
    };
    let rig = vendor.rig_at(guard, &format!("cam-{id}"), false);
    let tell = move |what| {
        // The watcher is gone at the end.
        let _ = news.send((Instant::now(), id, what));
    };
    let asked = tell.clone();
    *rig.stored.asked.lock().unwrap() = Some(Box::new(move || match always {
        Some(does @ Does::HasNoCredential) => asked(Heard::Did(does)),
        Some(does @ Does::IsDown) => {
            asked(Heard::Attempt);
            asked(Heard::Did(does));
        }
        _ => asked(Heard::Attempt),
    }));
    rig.down
        .store(always == Some(Does::IsDown), Ordering::SeqCst);
    let attempts = always != Some(Does::HasNoCredential);
    if !attempts {
        *rig.stored.login.lock().unwrap() = None;
    }
    let random = SplitMixJitter::new(random.next_u64());
    let stop = rig.stop.clone();
    let task = tokio::spawn(behave(vendor, rig, always, random, tell));
    (attempts, stop, task)
}

/// One host of the random test. Returns the most attempts that a camera saw go before it, and adds
/// to `did` what the cameras did.
async fn watch(vendor: Vendor, seed: u64, did: &mut HashMap<Does, usize>) -> usize {
    let mut random = SplitMixJitter::new(seed);
    let n = [2, 5, 9][usize::try_from(seed % 3).unwrap()];
    let guard = guard_of_host();
    let mut cameras = Vec::new();
    let mut tasks = Vec::new();
    let (tell, mut news) = mpsc::unbounded_channel();
    for id in 0..=n {
        let (attempts, stop, task) = start((vendor, &guard, id), &mut random, tell.clone());
        cameras.push(Camera {
            attempts,
            since: Some(Instant::now()),
            passed: 0,
        });
        tasks.push((stop, task));
    }
    let bound = 3 * n + 3;
    let longest = (PERIOD + Duration::from_secs(20)) * u32::try_from(bound).unwrap() + IN_LINE;
    let on_time = |now: Instant, camera: &Camera| {
        let waits = camera.since.map_or(Duration::ZERO, |since| now - since);
        assert!(!camera.attempts || waits <= longest, "{seed}: {waits:?}");
        waits
    };
    let mut most = 0;
    // Long enough that a camera could wait for too long: 3 to 9 hours.
    let end = Instant::now() + longest + Duration::from_hours(1);
    while let Ok(Some((now, id, what))) = timeout_at(end, news.recv()).await {
        match what {
            Heard::Did(does) => *did.entry(does).or_default() += 1,
            Heard::Up => cameras[id].since = None,
            Heard::Lost => cameras[id].since = Some(now),
            Heard::Attempt => {
                for (other, camera) in cameras.iter_mut().enumerate() {
                    let waits = on_time(now, camera);
                    if other == id {
                        (camera.since, camera.passed) = (Some(now), 0);
                    } else if camera.attempts && waits > IN_LINE {
                        camera.passed += 1;
                        most = most.max(camera.passed);
                        let passed = camera.passed;
                        assert!(passed <= bound, "{vendor:?} {seed}: {passed}");
                    }
                }
            }
        }
    }
    for camera in &cameras {
        on_time(end, camera);
    }
    for (stop, task) in tasks {
        assert!(!task.is_finished(), "{vendor:?} {seed}");
        task.abort();
        stop.cancel();
    }
    settle().await;
    most
}
