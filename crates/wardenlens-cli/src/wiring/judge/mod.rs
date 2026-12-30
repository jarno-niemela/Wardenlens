//! Learns the usual motion of each camera and judges its `motion` events (ADR 0017 sections 4 to 6): between the
//! reports of [`analysis`](super::analysis) and the engine of [`events`](super::events).
//!
//! ```text
//! analysis: ring of 10 s --reports--> judge task <--opened, closed (64)-- engine task
//!                                        +--leases, verdicts (256, for all)--> engine task --> hub --> socket, store
//! ```
//!
//! One task per camera, with the mask and the judge of that camera only. The mask outlives a restart in the index:
//! [`kept`] says when it is read and saved, and [`store`] how that stays behind the events.
//!
//! **Whatever goes wrong, the event is shown.** The task renews the lease of the engine only with a valid frame in its
//! hand. No frames, a warm-up, a decoder that hangs, a judge that hangs or has ended: the lease runs out 5 s after the
//! newest frame, and the engine shows what was filtered or pending. A report the task was too slow for is a hole in the
//! numbers of the frames, which the judge takes for doubt. A verdict that comes too late is refused by the engine.
//!
//! **Lost video** is the exception (ADR 0019 section 4). When no report comes for [`SILENCE`], and there is none for any frame
//! that the decoder has delivered, the task tells the engine once which events are filtered with complete evidence. Those
//! that only the analysis reported then stay filtered without a lease. A task that hangs or lags, and an analysis that
//! does not finish a frame, tell nothing.
//! [`events::judges`](super::events) says what happens when one of the queues is full.
//!
//! **Stop.** The task ends with the reports of its camera, or with the engine, and gives the mask back, which
//! [`Service::stop`] saves. If that happens, or if it panics, while the
//! service runs, one warning names the camera. (The release build ends with the first panic anywhere.)

mod kept;
mod log;
mod store;
#[cfg(test)]
pub(super) mod tests;

use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep_until};
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::{
    Activity, Judgement, Mode, MotionJudge, MotionMask, RaisedBy, Sensitivity,
};
use wardenlens_core::time::{DurationMs, MonoMs};
use wardenlens_index::Registration;
use wardenlens_ingest::CancelToken;

use self::kept::Kept;
use self::log::Lines;
pub(super) use self::store::Masks;
use super::analysis::{Arrived, Read, View};
use super::events::{FromJudge, NOTICE_CAPACITY, Notice};
use super::within;

/// The lease is renewed with the first valid frame this long after the last one that did: every second, since the
/// frame after it would come later than that.
const RENEW_AFTER: DurationMs = DurationMs::from_millis(800);
/// Video is lost when no report came for this long. Longer than the longest step between two frames that the analyser
/// takes for continuous video (1 s), and shorter than the 2 s after which the rules of the analysis end their event: the
/// engine must know that the evidence is complete before it hears of the loss.
const SILENCE: Duration = Duration::from_millis(1_500);

/// One camera, as [`start`] gets it.
pub(super) struct Input {
    pub(super) camera: CameraId,
    pub(super) view: View,
    /// What is known of its usual motion, unless more is stored.
    pub(super) mask: MotionMask,
    /// Where the mask is kept; `None`: only in memory.
    pub(super) home: Option<(Masks, Registration)>,
}

/// The running judges. Each gives back its mask.
pub(super) struct Service(Vec<(CameraId, JoinHandle<Option<Kept>>)>);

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
    work: impl Future<Output = Kept> + Send + 'static,
    stop: CancelToken,
) -> Option<Kept> {
    let mut task = JoinSet::new();
    task.spawn(work);
    let result = task.join_next().await;
    let is_panic = matches!(&result, Some(Err(e)) if e.is_panic());
    if is_panic || !stop.is_cancelled() {
        tracing::warn!(
            camera = %camera,
            is_panic,
            "the judge of the motion events has ended; all events of the camera are shown until the next start"
        );
    }
    result.and_then(Result::ok)
}

impl Service {
    /// A service of one task, which ends at once or never.
    #[cfg(test)]
    pub(super) fn fake(hangs: bool) -> Self {
        let task = tokio::spawn(async move {
            if hangs {
                std::future::pending::<()>().await;
            }
            None
        });
        Self(vec![(CameraId::new("cam-a").unwrap(), task)])
    }

    /// Waits for every task until `deadline`, and aborts those that overran it. They end when the analysis has. Then saves
    /// the masks, if there is time left: call it when the events are stored. A mask that is not saved is logged and does
    /// not count as an overrun.
    pub(super) async fn stop(self, deadline: Instant) -> bool {
        let (mut on_time, mut masks) = (true, Vec::new());
        for (id, task) in self.0 {
            let abort = task.abort_handle();
            if let Some(kept) = within(deadline, task).await {
                masks.extend(kept);
            } else {
                on_time = false;
                tracing::error!(camera = %id, "the judge of the motion events did not stop in time");
            }
            abort.abort();
        }
        for kept in masks {
            kept.finish(deadline).await;
        }
        on_time
    }
}

async fn run(input: Input, engine: mpsc::Sender<FromJudge>) -> Kept {
    let (notices, mut told) = mpsc::channel(NOTICE_CAPACITY);
    let mut reports = input.view.reports.reader();
    let camera = input.camera.clone();
    let mut judge = Judge::new(input);
    let mut out = vec![FromJudge::Join { camera, notices }];
    // When the video counts as lost, unless that was said already.
    let mut silent_at = None;
    loop {
        for message in out.drain(..) {
            if engine.send(message).await.is_err() {
                return judge.kept;
            }
        }
        tokio::select! {
            biased;
            // First, so that the lease is never renewed by a judge that does not know the events.
            notice = told.recv() => match notice {
                Some(notice) => judge.heed(notice, &mut out),
                None => return judge.kept,
            },
            done = judge.kept.job() => judge.kept.take(done),
            read = reports.next() => match read {
                Some(Read::Report(arrived)) => {
                    judge.observe(&arrived, &mut out);
                    silent_at = Instant::now().checked_add(SILENCE);
                }
                Some(Read::Missed(reports)) => judge.missed(reports),
                None => return judge.kept,
            },
            () = sleep_until(silent_at.unwrap_or_else(Instant::now)), if silent_at.is_some() => {
                silent_at = None;
                if reports.is_at_end() {
                    judge.lose_video(&mut out);
                }
            }
        }
    }
}

/// What the task of one camera knows.
struct Judge {
    camera: CameraId,
    view: View,
    kept: Kept,
    events: MotionJudge,
    /// The mode of the latest frame.
    mode: Option<Mode>,
    /// The frame that renewed the lease last.
    renewed: Option<MonoMs>,
    lines: Lines,
}

impl Judge {
    fn new(input: Input) -> Self {
        let Input {
            camera,
            view,
            mask,
            home,
        } = input;
        Self {
            kept: Kept::new(camera.clone(), mask, home),
            camera,
            view,
            events: MotionJudge::new(),
            mode: None,
            renewed: None,
            lines: Lines::default(),
        }
    }

    fn heed(&mut self, notice: Notice, out: &mut Vec<FromJudge>) {
        let mut found = Vec::new();
        match notice {
            Notice::Opened { id, times, sources } => {
                // No event has the analysis as a source yet (#849), so its sensitivity plays no part.
                let raised_by = RaisedBy::of(sources, Sensitivity::default());
                self.events.open(id, times, raised_by, &mut found);
            }
            Notice::Closed { id, at } => self.events.close(id, at, &mut found),
        }
        self.tell(&found, out);
    }

    fn observe(&mut self, arrived: &Arrived, out: &mut Vec<FromJudge>) {
        let (report, at) = (arrived.report.report(), arrived.at);
        self.mode = Some(report.mode);
        let mut found = Vec::new();
        self.events
            .observe(&report, None, at, self.kept.usable(), &mut found);
        self.tell(&found, out);
        if let Some(end) = self.kept.observe(&report)
            && !end.newly_learned.is_empty()
        {
            tracing::info!(
                camera = %self.camera,
                mode = ?end.mode,
                new_cells = end.newly_learned.len(),
                learned_cells = self.kept.mask().area(end.mode).len(),
                mask = self.kept.text(end.mode),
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

    /// No frame comes any more, and every one that came was judged.
    fn lose_video(&mut self, out: &mut Vec<FromJudge>) {
        let mut found = Vec::new();
        self.events.lose_video(&mut found);
        self.tell(&found, out);
        // The next valid frame renews the lease whenever it arrived, which ends all this in the engine.
        self.renewed = None;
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
                is_complete: judgement.is_complete,
            });
        }
    }

    fn mask_use(&self) -> &'static str {
        // Before the first frame it does not matter which mask it is.
        self.kept.text(self.mode.unwrap_or(Mode::Day))
    }
}
