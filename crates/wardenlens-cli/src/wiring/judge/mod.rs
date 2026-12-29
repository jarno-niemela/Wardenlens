//! Learns the usual motion of each camera and judges its `motion` events (ADR 0017 sections 4 to 6): between the
//! reports of [`analysis`](super::analysis) and the engine of [`events`](super::events).
//!
//! ```text
//! analysis: ring of 10 s --reports--> judge task <--opened, closed (64)-- engine task
//!                                        +--leases, verdicts (256, for all)--> engine task --> hub --> socket, store
//! ```
//!
//! One task per camera, with the mask and the judge of that camera only. The mask is in memory: after a start the
//! camera learns again, and nothing is filtered until it has.
//!
//! **Whatever goes wrong, the event is shown.** The task renews the lease of the engine only with a valid frame in its
//! hand. No frames, a warm-up, a decoder that hangs, a judge that hangs or has ended: the lease runs out 5 s after the
//! newest frame, and the engine shows what was filtered or pending. A report the task was too slow for is a hole in the
//! numbers of the frames, which the judge takes for doubt. A verdict that comes too late is refused by the engine.
//! [`events::judges`](super::events) says what happens when one of the queues is full.
//!
//! **Stop.** The task ends with the reports of its camera, or with the engine. If that happens, or if it panics, while the
//! service runs, one warning names the camera. (The release build ends with the first panic anywhere.)

mod log;
#[cfg(test)]
mod tests;

use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{Activity, Judgement, MaskUse, Mode, MotionJudge, MotionMask};
use wardenlens_core::time::{DurationMs, MonoMs};
use wardenlens_ingest::CancelToken;

use self::log::Lines;
use super::analysis::{Arrived, Read, View};
use super::events::{FromJudge, NOTICE_CAPACITY, Notice};
use super::within;

/// The lease is renewed with the first valid frame this long after the last one that did: every second, since the
/// frame after it would come later than that.
const RENEW_AFTER: DurationMs = DurationMs::from_millis(800);

/// One camera, as [`start`] gets it.
pub(super) struct Input {
    pub(super) camera: CameraId,
    pub(super) view: View,
    /// What is known of its usual motion.
    pub(super) mask: MotionMask,
}

/// The running judges.
pub(super) struct Service(Vec<(CameraId, JoinHandle<()>)>);

/// Starts a judge for each camera. `engine` is [`events::Service::judges`](super::events::Service::judges); a judge that
/// ends before `stop` is cancelled is reported.
pub(super) fn start(
    cameras: impl IntoIterator<Item = Input>,
    engine: &mpsc::Sender<FromJudge>,
    stop: &CancelToken,
) -> Service {
    let tasks = cameras.into_iter().map(|input| {
        let id = input.camera.clone();
        let work = watched(id.clone(), run(input, engine.clone()), stop.clone());
        (id, tokio::spawn(work))
    });
    Service(tasks.collect())
}

/// Does the `work` of a judge in a task of its own, which ends with this one, and says so if it ends too early.
async fn watched(
    camera: CameraId,
    work: impl Future<Output = ()> + Send + 'static,
    stop: CancelToken,
) {
    let mut task = JoinSet::new();
    task.spawn(work);
    let is_panic = matches!(task.join_next().await, Some(Err(e)) if e.is_panic());
    if is_panic || !stop.is_cancelled() {
        tracing::warn!(
            camera = %camera,
            is_panic,
            "the judge of the motion events has ended; all events of the camera are shown until the next start"
        );
    }
}

impl Service {
    /// A service of one task, which ends at once or never.
    #[cfg(test)]
    pub(super) fn fake(hangs: bool) -> Self {
        let task = tokio::spawn(async move {
            if hangs {
                std::future::pending::<()>().await;
            }
        });
        Self(vec![(CameraId::new("cam-a").unwrap(), task)])
    }

    /// Waits for every task until `deadline`, and aborts those that overran it. They end when the analysis has.
    pub(super) async fn stop(self, deadline: Instant) -> bool {
        let mut on_time = true;
        for (id, task) in self.0 {
            let abort = task.abort_handle();
            if within(deadline, task).await.is_none() {
                on_time = false;
                tracing::error!(camera = %id, "the judge of the motion events did not stop in time");
            }
            abort.abort();
        }
        on_time
    }
}

async fn run(input: Input, engine: mpsc::Sender<FromJudge>) {
    let (notices, mut told) = mpsc::channel(NOTICE_CAPACITY);
    let mut reports = input.view.reports.reader();
    let camera = input.camera.clone();
    let mut judge = Judge::new(input);
    let mut out = vec![FromJudge::Join { camera, notices }];
    loop {
        for message in out.drain(..) {
            if engine.send(message).await.is_err() {
                return;
            }
        }
        tokio::select! {
            biased;
            // First, so that the lease is never renewed by a judge that does not know the events.
            notice = told.recv() => match notice {
                Some(notice) => judge.heed(notice, &mut out),
                None => return,
            },
            read = reports.next() => match read {
                Some(Read::Report(arrived)) => judge.observe(&arrived, &mut out),
                Some(Read::Missed(reports)) => judge.missed(reports),
                None => return,
            },
        }
    }
}

/// What the task of one camera knows.
struct Judge {
    camera: CameraId,
    view: View,
    mask: MotionMask,
    events: MotionJudge,
    /// The mode of the latest frame.
    mode: Option<Mode>,
    /// The frame that renewed the lease last.
    renewed: Option<MonoMs>,
    lines: Lines,
}

impl Judge {
    fn new(Input { camera, view, mask }: Input) -> Self {
        Self {
            camera,
            view,
            mask,
            events: MotionJudge::new(),
            mode: None,
            renewed: None,
            lines: Lines::default(),
        }
    }

    fn heed(&mut self, notice: Notice, out: &mut Vec<FromJudge>) {
        let mut found = Vec::new();
        match notice {
            Notice::Opened { id, times } => self.events.open(id, times, &mut found),
            Notice::Closed { id, at } => self.events.close(id, at, &mut found),
        }
        self.tell(&found, out);
    }

    fn observe(&mut self, arrived: &Arrived, out: &mut Vec<FromJudge>) {
        let (report, at) = (arrived.report.report(), arrived.at);
        self.mode = Some(report.mode);
        let mut found = Vec::new();
        self.events.observe(&report, at, &self.mask, &mut found);
        self.tell(&found, out);
        if let Some(end) = self.mask.observe(&report)
            && !end.newly_learned.is_empty()
        {
            tracing::info!(
                camera = %self.camera,
                mode = ?end.mode,
                new_cells = end.newly_learned.len(),
                learned_cells = self.mask.area(end.mode).len(),
                mask = text_of(MaskUse::of(&self.mask, end.mode)),
                "a place with usual motion was learned"
            );
        }
        // A warm-up says nothing about the picture. Everything else is a frame that was judged.
        let is_valid = !matches!(report.activity, Activity::WarmingUp);
        let is_due = self
            .renewed
            .is_none_or(|last| at.saturating_duration_since(last) >= RENEW_AFTER);
        if is_valid && is_due {
            self.renewed = Some(at);
            let camera = self.camera.clone();
            out.push(FromJudge::Analysed { camera, frame: at });
        }
    }

    /// The next report shows the hole to the judge and the mask.
    fn missed(&self, reports: u64) {
        tracing::debug!(camera = %self.camera, reports, "the judge of the motion events was too slow for some frames");
    }

    fn tell(&mut self, found: &[Judgement], out: &mut Vec<FromJudge>) {
        for judgement in found {
            let analysis = self.view.state.borrow().as_str();
            self.lines
                .judged(&self.camera, *judgement, (self.mask_use(), analysis));
            out.push(FromJudge::Judged {
                camera: self.camera.clone(),
                id: judgement.event,
                verdict: judgement.verdict(),
            });
        }
    }

    fn mask_use(&self) -> &'static str {
        let of = |mode| MaskUse::of(&self.mask, mode);
        text_of(self.mode.map_or(MaskUse::Learning, of))
    }
}

/// How a mask is used, for the log. Only an `active` one filters.
const fn text_of(mask: MaskUse) -> &'static str {
    match mask {
        MaskUse::Active => "active",
        MaskUse::TooLarge => "too_large",
        _ => "learning",
    }
}
