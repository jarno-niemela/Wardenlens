//! Adversarial tests of the login guard per host (#784): a random recorder against a naive model,
//! and what dead or hostile channels cost a healthy one.

#![expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small counts and on times of the paused clock"
)]

use std::collections::{HashMap, HashSet};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Instant, sleep};

use super::both::{Asked, VENDORS, Vendor};
use super::*;

const PERIOD: Duration = Duration::from_mins(15);

fn guard_of_host() -> Arc<Guard> {
    Hosts::new(FingerprintKey::random().unwrap())
        .guard(&Host::new(HOST).unwrap(), NonZeroU16::new(8080).unwrap())
}

/// A channel whose logins never get an answer, until `stop`.
pub(super) fn dead(
    vendor: Vendor,
    guard: &Arc<Guard>,
    n: usize,
    stop: &wardenlens_ingest::CancelToken,
) {
    let mut rig = vendor.rig_at(guard, &format!("dead-{n}"), false);
    let stop = stop.clone();
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            tokio::select! {
                () = stop.cancelled() => return rig.end().await,
                asked = vendor.login(&mut rig, PASSWORD) => open.push(asked),
            }
        }
    });
}

/// A live connection for `time`, with a motion every 25 seconds so that it is never idle.
pub(super) async fn up(good: &mut Rig, camera: &mut Asked<DuplexStream>, time: Duration) {
    let end = Instant::now() + time;
    let mut on = true;
    while Instant::now() < end {
        camera.motion(on).await;
        assert!(matches!(
            good.items.recv().await,
            Some(Ok(SourceItem::Signal(_)))
        ));
        on = !on;
        sleep(Duration::from_secs(25)).await;
    }
}

/// Loses the connection. Returns the next one, and how long the camera was without.
async fn reconnect(
    vendor: Vendor,
    good: &mut Rig,
    camera: Asked<DuplexStream>,
) -> (Asked<DuplexStream>, Duration) {
    drop(camera);
    let start = Instant::now();
    good.lost().await;
    let mut camera = vendor.login(good, PASSWORD).await;
    camera.accept().await;
    good.connected().await;
    (camera, start.elapsed())
}

/// How long a camera with a right login needs to connect for the first time, and again after a
/// short loss of its own connection two hours later, next to `dead_channels` that never answer
/// and asked first.
async fn outage(vendor: Vendor, dead_channels: usize) -> (Duration, Duration) {
    let guard = guard_of_host();
    let stop = wardenlens_ingest::CancelToken::new();
    for n in 0..dead_channels {
        dead(vendor, &guard, n, &stop);
        settle().await;
    }
    let start = Instant::now();
    let mut good = vendor.rig_at(&guard, "good", false);
    let mut camera = vendor.login(&mut good, PASSWORD).await;
    camera.accept().await;
    good.connected().await;
    let first = start.elapsed();
    up(&mut good, &mut camera, Duration::from_hours(2)).await;
    let (_camera, again) = reconnect(vendor, &mut good, camera).await;
    stop.cancel();
    settle().await;
    good.end().await;
    (first, again)
}

/// ADR 0012 5.4: a camera that was connected waits for one attempt and one wait at most. One that
/// never was goes after the siblings that asked before it and were not tried either: an attempt
/// of 10 seconds for each, and a wait for each from the limit of the host on.
#[test]
fn dead_siblings_cost_a_healthy_camera_at_most_one_wait() {
    guarded(true, || async {
        // Per number of dead siblings, the seconds of the first connect: Baichuan, Dahua.
        for (n, seconds) in [
            (0, [0, 0]),
            (1, [10, 10]),
            (4, [40 + 2 * 900, 40 + 3 * 900]),
            (15, [150 + 13 * 900, 150 + 14 * 900]),
        ] {
            for (vendor, seconds) in VENDORS.into_iter().zip(seconds) {
                let (first, again) = outage(vendor, n).await;
                assert_eq!(first.as_secs(), seconds, "{vendor:?}, {n} dead");
                let limit = PERIOD + Duration::from_mins(1);
                assert!(again <= limit, "{vendor:?}, {n} dead: {again:?}");
            }
        }
    });
}

/// A channel that fails in a random way each time, or is refused once with a credential of its own.
fn flaky(
    vendor: Vendor,
    guard: &Arc<Guard>,
    (n, seed): (usize, u64),
    stop: &wardenlens_ingest::CancelToken,
) {
    let mut random = SplitMixJitter::new(seed);
    let stop = stop.clone();
    let mut rig = vendor.rig_at(guard, &format!("flaky-{n}"), false);
    let password = format!("pass-{n}");
    rig.store(USER, &password);
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let asked = tokio::select! {
                () = stop.cancelled() => return rig.end().await,
                asked = vendor.login(&mut rig, &password) => asked,
            };
            match random.next_u64() % 12 {
                0 => asked.refuse().await,
                1..=5 => open.push(asked),
                _ => {
                    sleep(Duration::from_millis(random.next_u64() % 9_000)).await;
                    drop(asked);
                }
            }
        }
    });
}

/// Whatever the siblings do and whenever the connection is lost, a camera that was connected is
/// connected again after its own retry delay (at most 3 seconds here), the attempt under way (10)
/// and one wait.
#[test]
fn a_camera_that_was_connected_is_back_within_one_attempt_and_one_wait() {
    guarded(true, || async {
        for vendor in VENDORS {
            let (mut worst, mut waited) = (Duration::ZERO, 0);
            for seed in 0..8 {
                let mut random = SplitMixJitter::new(seed);
                let guard = guard_of_host();
                let siblings = 1 + usize::try_from(random.next_u64() % 8).unwrap();
                let stop = wardenlens_ingest::CancelToken::new();
                for n in 0..siblings {
                    flaky(vendor, &guard, (n, random.next_u64()), &stop);
                }
                let mut good = vendor.rig_at(&guard, "good", false);
                let mut camera = vendor.login(&mut good, PASSWORD).await;
                camera.accept().await;
                good.connected().await;
                for _ in 0..12 {
                    let time = Duration::from_secs(31 + random.next_u64() % 1_200);
                    up(&mut good, &mut camera, time).await;
                    let (next, outage) = reconnect(vendor, &mut good, camera).await;
                    camera = next;
                    assert!(
                        outage <= PERIOD + Duration::from_secs(14),
                        "{vendor:?}, seed {seed}, {siblings} siblings: {outage:?}"
                    );
                    worst = worst.max(outage);
                    waited += u32::from(outage > Duration::from_mins(1));
                }
                stop.cancel();
                settle().await;
                good.end().await;
            }
            assert!(worst > PERIOD / 2, "{vendor:?}: {worst:?}");
            assert!(waited > 10, "{vendor:?}: {waited}");
        }
    });
}

/// What the recorder knows, written from ADR 0012 5.4 and not from the code.
struct Recorder {
    random: SplitMixJitter,
    /// Per channel, how many logins and when the latest was sent, since the host accepted one.
    unanswered: HashMap<usize, (u32, Instant)>,
    /// Per channel, the refused ones, and when. A refusal takes over what was unanswered.
    refused: HashMap<usize, (u32, Instant)>,
    /// The connection whose login has no answer yet.
    open: Option<(usize, u64)>,
    /// Connections whose source was stopped before the answer: it never learns it.
    gone: HashSet<u64>,
    /// Per channel, the users it was refused itself, until it has a login accepted.
    own: HashMap<usize, HashSet<String>>,
    /// Per channel, the users that were refused to any channel, until it has a login accepted, or
    /// anybody that user.
    held: HashMap<usize, HashSet<String>>,
    /// Per user, how often it was refused since it was last accepted, and when it was last sent
    /// or refused.
    refusals: HashMap<String, (u32, Instant)>,
    /// The user of the channel's latest login, if that one was accepted.
    accepted: HashMap<usize, String>,
    connections: u64,
    /// The channels whose latest login got a stale nonce.
    stale: HashSet<usize>,
    /// The chaos is over: every login is accepted.
    calm: bool,
    seen: HashMap<&'static str, u32>,
    faults: Vec<String>,
    /// The latest things that happened, for a fault.
    history: Vec<String>,
    /// Channel and connection.
    connected: HashSet<(usize, u64)>,
}

const CHANNELS: usize = 5;

impl Recorder {
    fn new(seed: u64) -> Self {
        Self {
            random: SplitMixJitter::new(seed),
            unanswered: HashMap::new(),
            refused: HashMap::new(),
            open: None,
            gone: HashSet::new(),
            own: HashMap::new(),
            held: HashMap::new(),
            refusals: HashMap::new(),
            accepted: HashMap::new(),
            connections: 0,
            stale: HashSet::new(),
            calm: false,
            seen: HashMap::new(),
            faults: Vec::new(),
            history: Vec::new(),
            connected: HashSet::new(),
        }
    }

    fn roll(&mut self, n: u64) -> u64 {
        self.random.next_u64() % n
    }

    fn note(&mut self, channel: usize, what: &str) {
        let line = format!("{:?} {channel}: {what}", Instant::now());
        self.history.push(line);
    }

    fn login(&mut self, channel: usize, user: &str, connection: u64) {
        let now = Instant::now();
        if self.open.is_some_and(|(_, c)| c != connection) {
            let recent = self.history.len().saturating_sub(6);
            let recent = &self.history[recent..];
            self.faults
                .push(format!("{channel}: two at a time {recent:#?}"));
        }
        if self.own.entry(channel).or_default().contains(user) {
            self.faults.push(format!("{channel}: {user} was refused"));
        }
        if self.held.entry(channel).or_default().contains(user) {
            let (times, at) = self.refusals[user];
            let had_it = self.accepted.get(&channel).is_some_and(|u| u == user);
            if had_it && times == 1 && now - at >= PERIOD {
                *self.seen.entry("sent again").or_default() += 1;
            } else {
                self.faults.push(format!(
                    "{channel}: {user} is held back: {had_it} {times} {:?}",
                    now - at
                ));
            }
        }
        if let Some((_, at)) = self.refusals.get_mut(user) {
            *at = now;
        }
        self.accepted.remove(&channel);
        // Its own refusals do not slow a channel.
        let others = self.refused.iter().filter(|(c, _)| **c != channel);
        let failed: Vec<_> = self.unanswered.iter().chain(others).collect();
        let count: u32 = failed.iter().map(|(_, (n, _))| n).sum();
        let last = failed.iter().map(|(_, (_, at))| *at).max();
        if count >= 2 && last.is_some_and(|last| now - last < PERIOD) {
            let recent = self.history.len().saturating_sub(12);
            self.faults.push(format!(
                "{channel}: login of {user} after {count}, {:?}, {:?} after: {:#?}",
                now,
                last.map(|l| now - l),
                &self.history[recent..]
            ));
        }
        let own = self.unanswered.entry(channel).or_insert((0, now));
        *own = (own.0 + 1, now);
        self.open = Some((channel, connection));
        self.note(channel, &format!("login of {user}"));
    }

    fn accept(&mut self, channel: usize, user: String, connection: u64) {
        self.unanswered.clear();
        self.refused.clear();
        self.own.entry(channel).or_default().clear();
        self.held.entry(channel).or_default().clear();
        for held in self.held.values_mut() {
            held.remove(&user);
        }
        self.refusals.remove(&user);
        self.accepted.insert(channel, user);
        self.connected.insert((channel, connection));
    }

    fn refuse(&mut self, channel: usize, user: String) {
        let now = Instant::now();
        let (sent, _) = self.unanswered.remove(&channel).unwrap();
        let refused = self.refused.entry(channel).or_insert((0, now));
        *refused = (refused.0 + sent, now);
        self.own.entry(channel).or_default().insert(user.clone());
        for c in 0..CHANNELS {
            self.held.entry(c).or_default().insert(user.clone());
        }
        let refusals = self.refusals.entry(user).or_insert((0, now));
        *refusals = (refusals.0 + 1, now);
    }

    /// What the login of `user` comes to, its status line and headers. `None` when its source was
    /// stopped meanwhile.
    fn answer(
        &mut self,
        (channel, connection): (usize, u64),
        user: String,
        roll: u64,
        challenge: &str,
    ) -> Option<(&'static str, &'static str, String)> {
        if self.gone.contains(&connection) {
            return None;
        }
        // A second stale nonce in one attempt is a refusal (ADR 0012 5.2): say so plainly.
        let twice = !self.stale.insert(channel);
        let roll = if roll == 3 && twice { 2 } else { roll };
        if roll != 3 {
            self.stale.remove(&channel);
        }
        let empty = "Content-Length: 0\r\n";
        let answer = match roll {
            0 | 1 => {
                self.accept(channel, user, connection);
                ("accepted", "200 OK", STREAM.to_owned())
            }
            2 => {
                self.refuse(channel, user);
                ("refused", "401 Unauthorized", empty.to_owned())
            }
            3 => {
                let more = format!("{challenge}, stale=true\r\n{empty}");
                ("stale", "401 Unauthorized", more)
            }
            4 => ("busy", "503 Busy", empty.to_owned()),
            5 => ("closed", "", String::new()),
            _ => ("hangs", "", String::new()),
        };
        *self.seen.entry(answer.0).or_default() += 1;
        self.note(channel, answer.0);
        if answer.0 != "hangs" {
            self.open = None;
        }
        Some(answer)
    }
}

async fn head(wire: &mut DuplexStream) -> Option<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(wire.read_u8().await.ok()?);
    }
    Some(String::from_utf8(head).unwrap())
}

async fn answer(wire: &mut DuplexStream, status: &str, more: &str) {
    let text = format!("HTTP/1.1 {status}\r\n{more}\r\n");
    // The source may be gone.
    let _ = wire.write_all(text.as_bytes()).await;
}

const STREAM: &str = "Connection: close\r\nContent-Type: multipart/x-mixed-replace; boundary=b\r\n";

/// One connection to the recorder.
async fn serve(channel: usize, mut wire: DuplexStream, recorder: Arc<Mutex<Recorder>>) {
    let id = {
        let mut r = recorder.lock().unwrap();
        r.connections += 1;
        r.connections
    };
    let mut nonce = 0;
    while let Some(request) = head(&mut wire).await {
        nonce += 1;
        let challenge = format!(
            "WWW-Authenticate: Digest realm=\"r\", qop=\"auth\", algorithm=SHA-256, \
             nonce=\"n{id}x{nonce}\""
        );
        let Some(user) = request.split("username=\"").nth(1) else {
            let without_login = {
                let mut r = recorder.lock().unwrap();
                !r.calm && r.roll(20) == 0
            };
            if without_login {
                *recorder.lock().unwrap().seen.entry("no login").or_default() += 1;
                answer(&mut wire, "200 OK", STREAM).await;
                sleep(Duration::from_secs(40)).await;
                return;
            }
            let more = format!("{challenge}\r\nContent-Length: 0\r\n");
            answer(&mut wire, "401 Unauthorized", &more).await;
            continue;
        };
        let user = user.split('"').next().unwrap().to_owned();
        let (roll, wait) = {
            let mut r = recorder.lock().unwrap();
            r.login(channel, &user, id);
            let roll = if r.calm { 0 } else { r.roll(7) };
            (roll, r.roll(3_000))
        };
        sleep(Duration::from_millis(wait)).await;
        let decided = recorder
            .lock()
            .unwrap()
            .answer((channel, id), user, roll, &challenge);
        let Some((name, status, more)) = decided else {
            return;
        };
        match name {
            "closed" => return,
            "hangs" => {
                let _ = wire.read_u8().await;
                break;
            }
            "accepted" => {
                answer(&mut wire, status, &more).await;
                let calm = recorder.lock().unwrap().calm;
                if calm {
                    pending::<()>().await;
                }
                let up = recorder.lock().unwrap().roll(300);
                sleep(Duration::from_secs(up)).await;
                recorder.lock().unwrap().connected.remove(&(channel, id));
                return;
            }
            _ => answer(&mut wire, status, &more).await,
        }
    }
    let mut r = recorder.lock().unwrap();
    if r.open == Some((channel, id)) {
        r.open = None;
    }
}

/// Two days of a recorder with five channels whose answers, denials, changed credentials and
/// stopped sources are random: at no time does it see two open logins, a login it refused before
/// (but for the one that ADR 0012 5.4 allows), or a third failed one within 15 minutes. After it
/// all, every channel connects.
#[test]
fn a_random_recorder_never_sees_more_than_one_source_may_send() {
    guarded(true, || async {
        let mut seen: HashMap<&str, u32> = HashMap::new();
        for seed in 0..8 {
            let recorder = Arc::new(Mutex::new(Recorder::new(seed)));
            let guard = guard_of_host();
            let start = |channel: usize, user: u64| {
                let id = format!("cam-{channel}");
                let mut rig = Vendor::Dahua.rig_at(&guard, &id, false);
                rig.store(&format!("user-{user}"), PASSWORD);
                let (_, none) = mpsc::unbounded_channel();
                let mut cameras = std::mem::replace(&mut rig.cameras, none);
                let recorder = Arc::clone(&recorder);
                tokio::spawn(async move {
                    while let Some(wire) = cameras.recv().await {
                        tokio::spawn(serve(channel, wire, Arc::clone(&recorder)));
                    }
                });
                rig
            };
            let mut rigs: Vec<Rig> = (0..CHANNELS).map(|c| start(c, 0)).collect();
            for _ in 0..500 {
                let (pause, channel, what, user) = {
                    let mut r = recorder.lock().unwrap();
                    (r.roll(700), r.roll(5), r.roll(6), r.roll(5))
                };
                sleep(Duration::from_secs(pause)).await;
                let channel = usize::try_from(channel).unwrap();
                match what {
                    0 => {
                        rigs[channel].deny(true);
                        recorder.lock().unwrap().note(channel, "denied from now on");
                    }
                    1 | 2 => rigs[channel].deny(false),
                    3 => {
                        let rig = std::mem::replace(&mut rigs[channel], start(channel, user));
                        {
                            let mut r = recorder.lock().unwrap();
                            if let Some((_, id)) = r.open.take_if(|(c, _)| *c == channel) {
                                r.gone.insert(id);
                            }
                        }
                        rig.end().await;
                        recorder.lock().unwrap().note(channel, "source stopped");
                    }
                    _ => rigs[channel].store(&format!("user-{user}"), PASSWORD),
                }
            }
            recorder.lock().unwrap().calm = true;
            for rig in &rigs {
                rig.deny(false);
                rig.store("user-good", PASSWORD);
            }
            sleep(Duration::from_hours(2)).await;
            for rig in rigs {
                rig.end().await;
            }
            let r = recorder.lock().unwrap();
            assert!(r.faults.is_empty(), "seed {seed}: {:?}", r.faults);
            let up: HashSet<_> = r.connected.iter().map(|(c, _)| c).collect();
            assert_eq!(up.len(), CHANNELS, "seed {seed}");
            for (name, n) in &r.seen {
                *seen.entry(name).or_default() += n;
            }
        }
        for name in [
            "accepted", "refused", "stale", "busy", "closed", "hangs", "no login",
        ] {
            assert!(seen.get(name).is_some_and(|n| *n > 20), "{name}: {seen:?}");
        }
        assert!(seen.get("sent again").is_some_and(|n| *n > 5), "{seen:?}");
    });
}

/// A camera whose own login the host has accepted comes back after a short loss, although the host
/// refused the same login for another channel (a right without which only that channel fails, or
/// a repeated nonce count, note 10.3): 15 minutes after the refusal it sends it once more. That
/// frees the login for the other channels, but not for the one that was refused.
#[test]
fn a_refusal_of_a_sibling_does_not_end_a_camera_whose_login_was_accepted() {
    guarded(true, || async {
        for vendor in VENDORS {
            let guard = guard_of_host();
            let mut good = vendor.rig_at(&guard, "good", false);
            let mut camera = vendor.login(&mut good, PASSWORD).await;
            camera.accept().await;
            good.connected().await;
            let mut other = vendor.rig_at(&guard, "other", false);
            vendor.login(&mut other, PASSWORD).await.refuse().await;
            let refused = Instant::now();
            let mut third = vendor.rig_at(&guard, "third", false);
            settle().await;
            let dials = (other.dials(), third.dials());
            drop(camera);
            good.lost().await;
            let mut camera = vendor.login(&mut good, PASSWORD).await;
            let after = refused.elapsed();
            // The longest retry delay is 30 seconds.
            assert!(after >= PERIOD, "{vendor:?}: {after:?}");
            assert!(after <= PERIOD + Duration::from_secs(31), "{after:?}");
            assert_eq!((other.dials(), third.dials()), dials, "{vendor:?}");
            camera.accept().await;
            good.connected().await;
            let mut camera = vendor.login(&mut third, PASSWORD).await;
            assert!(refused.elapsed() <= after + Duration::from_secs(31));
            camera.accept().await;
            third.connected().await;
            sleep(Duration::from_hours(24)).await;
            assert_eq!(other.dials(), dials.0, "{vendor:?}: it stays refused");
            for rig in [good, other, third] {
                rig.end().await;
            }
        }
    });
}
