//! From reports of moving cells, made by hand, to verdicts on the event socket and in the store: the real judge, engine,
//! hub, writer, index and router, on paused time. No picture, no decoder, no camera.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "tests: small bounded synthetic values"
)]

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{Semaphore, mpsc, watch};
use wardenlens_core::camera::StreamSet;
use wardenlens_core::events::{
    Arrival, EnginePolicy, Event, EventId, EventKind, EventLister, EventSource, RawSignal,
    SignalSource, SignalState, SourceError, SourceItem,
};
use wardenlens_core::motion::{
    Blob, Cell, CellSet, EndedTrack, KeptReport, LightStep, Report, StepCause, TrackId, ValidFrame,
};
use wardenlens_core::storage::StorageSnapshot;
use wardenlens_core::time::{MonotonicClock, Timestamp, UnixMs};
use wardenlens_index::Index;
use wardenlens_ingest::InstantClock;

use super::super::analysis::{Reports, State, Writer};
use super::super::events::{self, EventDriver, EventInput, EventInputs, Ports};
use super::super::index::SharedIndex;
use super::super::tests::events_ws_300::{Client, Rig, rig_of_events};
use super::store::{MaskStore, MaskTable};
use super::*;
use crate::test_support::ThreadLog;

mod adversary_824;
mod adversary_858;
mod adversary_920;
mod adversary_920_r2;
mod areas_920;
mod faults;
pub(in crate::wiring) mod kept;
mod lost_video;
mod parts;
mod restart;
mod verdicts;

/// The wall clock at the start of a test.
const T0: i64 = 1_700_000_000_000;
const FRAME: Duration = Duration::from_millis(200);
/// A frame reaches the judge this long after its video arrived.
const DELAY: u64 = 100;

fn cam(id: &str) -> CameraId {
    CameraId::new(id).unwrap()
}

// ---- what moves ----

/// A rectangle of cells.
fn area(column: u8, row: u8, width: u8, height: u8) -> CellSet {
    (row..row + height)
        .flat_map(|r| (column..column + width).map(move |c| Cell::new(c, r).unwrap()))
        .collect()
}

/// What moves in one frame, each with the number of its track.
type Shot = Vec<(CellSet, u64)>;

fn quiet(frames: usize) -> Vec<Shot> {
    vec![Vec::new(); frames]
}

/// A plant of 3x3 cells that swings by one cell. [`learned`] knows it.
fn plant(frames: usize) -> Vec<Shot> {
    let at = |k: usize| area(5 + u8::try_from(k / 2 % 2).unwrap(), 10, 3, 3);
    (0..frames).map(|k| vec![(at(k), 1)]).collect()
}

/// The plant, and somebody of 2x5 cells who crosses the picture far from it.
fn plant_and_person(frames: usize) -> Vec<Shot> {
    let mut shots = plant(frames);
    for (k, shot) in shots.iter_mut().enumerate() {
        shot.push((area(20 + u8::try_from(k % 8).unwrap(), 8, 2, 5), 2));
    }
    shots
}

/// Turns shots into reports, as the analyser does.
#[derive(Default)]
struct Film {
    next: u64,
    live: Vec<EndedTrack>,
}

impl Film {
    /// `None`: a warm-up.
    fn report(&mut self, shot: Option<&Shot>) -> KeptReport {
        let frame = self.next;
        self.next += 1;
        let blobs: Vec<Blob> = shot
            .into_iter()
            .flatten()
            .map(|(cells, track)| Blob::for_test(*cells, TrackId::for_test(*track)))
            .collect();
        let goes_on = |t: &EndedTrack| blobs.iter().any(|b| b.track() == t.id);
        let (mut live, ended): (Vec<_>, Vec<_>) = self.live.drain(..).partition(goes_on);
        for blob in &blobs {
            let id = blob.track();
            match live.iter_mut().find(|t| t.id == id) {
                Some(track) => track.last = frame,
                None => live.push(EndedTrack {
                    id,
                    first: frame,
                    last: frame,
                }),
            }
        }
        self.live = live;
        let cells = blobs.iter().flat_map(|b| b.cells().iter()).collect();
        Report {
            frame,
            mode: Mode::Day,
            is_plain: false,
            spread: 4_000,
            is_step_while_settling: false,
            is_repeat: false,
            ended: &ended,
            activity: match shot {
                Some(_) => Activity::Valid(ValidFrame::for_test(cells, false, &blobs, &[])),
                None => Activity::WarmingUp,
            },
        }
        .into()
    }

    fn light_step(&mut self) -> KeptReport {
        let changed = area(0, 0, 32, 20);
        let cause = StepCause::Brightness;
        let mut kept = self.report(None);
        let report = Report {
            activity: Activity::LightStep(LightStep { cause, changed }),
            ..kept.report()
        };
        kept = report.into();
        kept
    }
}

/// A judge by itself, whose analysis is never asked.
fn lone_judge(mask: MotionMask) -> Judge {
    let (_, reports) = Writer::new();
    let (_, state) = watch::channel(State::Analysing);
    Judge::new(Input {
        camera: cam("cam-a"),
        view: View { state, reports },
        mask,
        home: None,
    })
}

const SLOTS: usize = 24 * 12 + 3;

/// The reports of these slots of 25 hours with `gust`, of at most 150 frames, 8 times in each of 3 slots of 5 minutes, in 6
/// different hours.
fn watch(slots: std::ops::Range<usize>, gust: &[Shot], mut see: impl FnMut(KeptReport)) {
    let (mut film, still) = (Film::default(), Shot::new());
    for slot in slots {
        let is_windy = slot % 12 < 3 && matches!(slot / 12, 0..=4 | 24);
        for frame in 0..1500 {
            let shot = gust.get(frame % 150).filter(|_| is_windy && frame < 1200);
            see(film.report(Some(shot.unwrap_or(&still))));
        }
    }
}

/// The mask after 25 hours with the plant.
pub(in crate::wiring) fn learned() -> MotionMask {
    static MASK: OnceLock<MotionMask> = OnceLock::new();
    let learn_the_last = || {
        let mut mask = almost_learned();
        watch(SLOTS - 1..SLOTS, &plant(20), |report| {
            let _ = mask.observe(&report.report());
        });
        mask
    };
    MASK.get_or_init(learn_the_last).clone()
}

/// The same before the last slot, which the plant still needs.
fn almost_learned() -> MotionMask {
    static MASK: OnceLock<MotionMask> = OnceLock::new();
    let learn_most = || {
        let mut mask = MotionMask::new();
        watch(0..SLOTS - 1, &plant(20), |report| {
            let _ = mask.observe(&report.report());
        });
        mask
    };
    let mask = MASK.get_or_init(learn_most).clone();
    assert!(mask.area(Mode::Day).is_empty());
    mask
}

/// The mask of a judge after 25 hours with `gust`.
fn learn(gust: &[Shot]) -> MotionMask {
    let mut judge = lone_judge(MotionMask::new());
    let (mut at, mut out) = (0, Vec::new());
    watch(0..SLOTS, gust, |report| {
        let arrived = Arrived {
            at: MonoMs::from_millis(at),
            report,
        };
        judge.observe(&arrived, &mut out);
        at += 200;
        out.clear();
    });
    judge.kept.mask().clone()
}

// ---- the service around the judges ----

struct Source(mpsc::UnboundedReceiver<SourceItem>);

impl EventDriver for Source {}

impl SignalSource for Source {
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        match self.0.recv().await {
            Some(item) => Ok(item),
            None => std::future::pending().await,
        }
    }
}

/// The analysis of one camera, played by the test.
struct Camera {
    film: Film,
    reports: Option<Writer>,
    state: watch::Sender<State>,
}

/// What the socket told: the change, the number of the event, its verdict with the reason, and whether it is open.
type Told = (String, u64, String, bool);

/// An index with the cameras `cam-a` and `cam-b`. It outlives the services of a test, like the file.
#[derive(Clone)]
struct Base {
    index: SharedIndex,
    background: super::super::index::BackgroundIndex,
    _dir: Arc<tempfile::TempDir>,
}

impl Base {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(dir.path(), private).unwrap();
        let mut index = Index::open(&dir.path().join("index.db")).unwrap();
        for id in ["cam-a", "cam-b"] {
            let path = |text| wardenlens_core::camera::RtspPath::new(text).unwrap();
            let record = wardenlens_index::CameraRecord::new(
                cam(id),
                wardenlens_core::camera::ModelRef::new("acme", "c1").unwrap(),
                std::num::NonZeroU16::new(554).unwrap(),
                StreamSet::new(path("/one"), Some(path("/two"))),
            );
            let now = UnixMs::new(T0).unwrap();
            index.upsert_camera(&record, &[], now).unwrap();
        }
        let (index, background) = super::super::index::handles(index);
        Self {
            index,
            background,
            _dir: Arc::new(dir),
        }
    }

    async fn registration(&self, id: &str) -> Registration {
        let id = cam(id);
        let read = self.index.read(move |i| i.get_camera(&id, &[]).unwrap());
        read.await.unwrap().unwrap().registration()
    }

    /// What is stored for this registration.
    async fn stored(&self, of: &Registration) -> Option<Vec<u8>> {
        let of = of.clone();
        let read = self.index.read(move |i| i.learned_mask(&of).unwrap());
        read.await.unwrap()
    }
}

pub(in crate::wiring) struct World {
    cameras: Vec<Camera>,
    signals: mpsc::UnboundedSender<SourceItem>,
    ports: Ports,
    service: events::Service,
    judges: Service,
    masks: MaskPort,
    mono: InstantClock,
    /// Added to the wall clock.
    step: Arc<std::sync::atomic::AtomicI64>,
    server: Rig,
    /// The events that a client of the socket heard. It reads all the time, or it would miss a ping.
    heard: mpsc::UnboundedReceiver<Value>,
    _base: Base,
    _storage: watch::Sender<StorageSnapshot>,
    stop: CancelToken,
}

/// The policy of the product, but `max_open` is a minute.
fn a_minute() -> EnginePolicy {
    EnginePolicy::new(DurationMs::from_secs(5), DurationMs::from_secs(60)).unwrap()
}

impl World {
    /// Camera `cam-a`, whose judge knows the plant, and which has been quiet for 4 s.
    async fn new() -> Self {
        let mut world = Self::with(&[("cam-a", learned())], EnginePolicy::default()).await;
        world.play(&quiet(20)).await;
        world
    }

    async fn with(cameras: &[(&str, MotionMask)], policy: EnginePolicy) -> Self {
        let cameras: Vec<_> = cameras
            .iter()
            .map(|(id, mask)| (*id, mask.clone(), None))
            .collect();
        Self::on(Base::new(), cameras, policy, None).await
    }

    /// Camera `cam-a`, whose judge knows the plant, with the reports of a real analysis.
    pub(in crate::wiring) async fn watching(view: View, mono: InstantClock) -> Self {
        let cameras = vec![("cam-a", learned(), None)];
        let policy = EnginePolicy::default();
        Self::on_views(Base::new(), cameras, (policy, None), (mono, Some(view))).await
    }

    /// A service on `base`. A camera with a registration keeps its mask there, or in `store`.
    async fn on(
        base: Base,
        cameras: Vec<(&str, MotionMask, Option<Registration>)>,
        policy: EnginePolicy,
        store: Option<Arc<dyn MaskStore>>,
    ) -> Self {
        Self::on_views(base, cameras, (policy, store), (InstantClock::new(), None)).await
    }

    /// The same. With a `view` the reports of every camera are those.
    async fn on_views(
        base: Base,
        cameras: Vec<(&str, MotionMask, Option<Registration>)>,
        (policy, store): (EnginePolicy, Option<Arc<dyn MaskStore>>),
        (mono, view): (InstantClock, Option<View>),
    ) -> Self {
        let step = Arc::<std::sync::atomic::AtomicI64>::default();
        let (signals, source) = mpsc::unbounded_channel();
        let input = EventInput {
            camera: cam("cam-a"),
            channel: EventSource::Onvif,
            source: Source(source),
        };
        let (shift, begin) = (Arc::clone(&step), Instant::now());
        let inputs = EventInputs::new(mono, vec![input]).with_wall(move || {
            let gone = i64::try_from(begin.elapsed().as_millis()).unwrap();
            let shift = shift.load(std::sync::atomic::Ordering::SeqCst);
            Timestamp::from_unix_millis(T0 + gone + shift)
        });
        let (storage, snapshot) = watch::channel(StorageSnapshot::initial());
        let tuning = events::Tuning {
            policy,
            ..events::Tuning::default()
        };
        let (service, ports) = events::start(&base.index, inputs, snapshot, tuning);
        let ending = CancelToken::new();
        let store = store.unwrap_or_else(|| Arc::new(MaskTable(base.index.clone())));
        let masks = Masks::of(store, service.has_unwritten(), &ending);
        let (mut played, mut inputs) = (Vec::new(), Vec::new());
        for (id, mask, of) in cameras {
            let (writer, reports) = Writer::new();
            let (state, seen) = watch::channel(State::Analysing);
            played.push(Camera {
                film: Film::default(),
                reports: Some(writer),
                state,
            });
            inputs.push(Input {
                camera: cam(id),
                view: view.clone().unwrap_or(View {
                    state: seen,
                    reports,
                }),
                mask,
                home: of.map(|of| (masks.clone(), of)),
            });
        }
        let mut judges = start(inputs, service.judges(), &ending);
        let port = judges.port(masks, service.verdict_counts());
        let server = rig_of_events(ports.clone());
        let mut client = Client::open(&server, &server.bearers[0]).await;
        while client.message().await["type"] != "snapshot" {}
        let (told, heard) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let message = client.message().await;
                if message["type"] == "event" && told.send(message).is_err() {
                    return;
                }
            }
        });
        Self {
            cameras: played,
            signals,
            ports,
            service,
            judges,
            masks: port,
            mono,
            step,
            server,
            heard,
            _base: base,
            _storage: storage,
            stop: ending,
        }
    }

    /// The first camera sends these frames, one every 200 ms.
    async fn play(&mut self, shots: &[Shot]) {
        for shot in shots {
            self.show(0, Some(shot));
            tokio::time::sleep(FRAME).await;
        }
    }

    /// `None`: a frame of a warm-up.
    fn show(&mut self, camera: usize, shot: Option<&Shot>) {
        let report = self.cameras[camera].film.report(shot);
        self.push(camera, report);
    }

    fn push(&mut self, camera: usize, report: KeptReport) {
        let at = MonoMs::from_millis(self.mono.now().as_millis().saturating_sub(DELAY));
        let reports = self.cameras[camera].reports.as_ref().unwrap();
        reports.push(Arrived { at, report });
    }

    /// Time without a frame.
    pub(in crate::wiring) async fn nothing(&mut self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    fn signal(&self, camera: &str, kind: EventKind, state: SignalState) {
        self.signal_of(EventSource::Onvif, camera, kind, state);
    }

    fn signal_of(&self, source: EventSource, camera: &str, kind: EventKind, state: SignalState) {
        let at = self.arrival();
        let signal = RawSignal::new(cam(camera), kind, source, state, at);
        self.signals.send(SourceItem::Signal(signal)).unwrap();
    }

    fn arrival(&self) -> Arrival {
        let wall = T0
            + i64::try_from(self.mono.now().as_millis()).unwrap()
            + self.step.load(std::sync::atomic::Ordering::SeqCst);
        Arrival {
            wall: UnixMs::new(wall).unwrap(),
            mono: self.mono.now(),
        }
    }

    fn starts(&self) {
        self.signal("cam-a", EventKind::Motion, SignalState::Active);
    }

    fn stops(&self) {
        self.signal("cam-a", EventKind::Motion, SignalState::Inactive);
    }

    /// The events the socket has told since the last call.
    async fn messages(&mut self) -> Vec<Value> {
        self.nothing(1).await;
        std::iter::from_fn(|| self.heard.try_recv().ok()).collect()
    }

    async fn told(&mut self) -> Vec<Told> {
        let told = self.messages().await;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let of = |m: &Value| {
            let (event, mut verdict) = (&m["event"], text(&m["event"]["verdict"]));
            if verdict == "filtered" {
                verdict = format!("filtered {}", text(&event["filter_reason"]));
            } else {
                assert!(event["filter_reason"].is_null(), "{m}");
            }
            let id = event["id"].as_u64();
            let id = id.or_else(|| event["id"].as_str()?.parse().ok()).unwrap();
            (text(&m["change"]), id, verdict, event["ended_at"].is_null())
        };
        told.iter().map(of).collect()
    }

    /// The stored event, once the writer has had time for it.
    async fn stored(&self, id: u64) -> Event {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let id = EventId::new(id).unwrap();
        EventLister::get(&self.ports, id).await.unwrap().unwrap()
    }

    pub(in crate::wiring) async fn stored_verdict(&self, id: u64) -> String {
        self.stored(id).await.verdict().as_str().to_owned()
    }

    /// The events a client sees as open that connects now.
    async fn open_for_a_new_client(&self) -> usize {
        let mut client = Client::open(&self.server, &self.server.bearers[0]).await;
        loop {
            let message = client.message().await;
            if message["type"] == "snapshot" {
                return message["events"].as_array().unwrap().len();
            }
        }
    }

    /// As the service stops: the events are stored before the masks.
    pub(in crate::wiring) async fn stop(mut self) {
        self.stop.cancel();
        for camera in &mut self.cameras {
            camera.reports = None;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        assert!(self.service.stop(deadline).await);
        assert!(
            self.judges.stop(deadline).await,
            "the judges end by themselves"
        );
    }
}

fn told(change: &str, id: u64, verdict: &str, is_open: bool) -> Told {
    (change.to_owned(), id, verdict.to_owned(), is_open)
}

const USUAL: &str = "filtered usual_motion";
