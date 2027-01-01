//! Learns the usual motion of each camera and judges its `motion` events (ADR 0017 sections 4 to 6): between the
//! reports of [`analysis`](super::analysis) and the engine of [`events`](super::events).
//!
//! ```text
//! analysis: ring of 10 s --reports--> judge task <--opened, closed (64)-- engine task
//!                                        +--leases, verdicts (256, for all)--> engine task --> hub --> socket, store
//! ```
//!
//! One task per camera, with the mask and the judge of that camera only. The mask outlives a restart in the index:
//! [`kept`] says when it is read and saved, and [`store`] how that stays behind the events. A user reads and changes it
//! through [`port`], also for a camera that is not analysed: a keeper then holds its mask instead of a judge.
//!
//! **Whatever goes wrong, the event is shown.** The task renews the lease of the engine only with a valid frame in its
//! hand. No valid frame, a decoder that hangs, a judge that hangs or has ended: the lease runs out 5 s after the
//! newest frame, and the engine shows what was filtered or pending. A report the task was too slow for is a hole in the
//! numbers of the frames, which the judge takes for doubt. A verdict that comes too late is refused by the engine.
//!
//! **Lost video** is the exception (ADR 0019 section 4). When no report comes for [`SILENCE`] and no video has arrived
//! that this task has not seen ([`Silence`]), it tells the engine once which events are filtered with complete evidence.
//! Those that only the analysis reported then stay filtered without a lease. If the task hangs or lags, if the decoder finds
//! nothing it can decode, hangs or gets no processor time, or if the analysis does not finish a frame, nothing is told.
//! What the task said ends in three ways:
//!
//! * the next valid frame of new video renews the lease;
//! * the task finds that video went unseen, before the loss or after it, and takes it back. It looks at every report, and
//!   whenever the decoder says something new;
//! * the engine does so without this task: when it has ended, or 10 s after [`tell_of_video`] said that video arrives
//!   again, if no valid frame was judged by then.
//!
//! [`events::judges`](super::events) says what happens when one of the queues is full.
//!
//! **Stop.** The task ends with the reports of its camera, or with the engine, and gives the mask back, which
//! [`Service::stop`] saves. If that happens, or if it panics, while the
//! service runs, one warning names the camera. (The release build ends with the first panic anywhere.)

mod edit;
mod kept;
mod log;
mod port;
mod store;
#[cfg(test)]
pub(super) mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{Instant, sleep_until};
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::VerdictCounts;
use wardenlens_core::motion::{
    Activity, Judgement, Mode, MotionJudge, MotionMask, RaisedBy, Sensitivity,
};
use wardenlens_core::time::{DurationMs, MonoMs};
use wardenlens_decode::Intake;
use wardenlens_index::Registration;
use wardenlens_ingest::CancelToken;

use self::kept::{Done, Kept};
use self::log::Lines;
pub(super) use self::port::MaskPort;
use self::port::{Desk, Requests};
pub(super) use self::store::Masks;
use super::analysis::{Arrived, PAUSE, Read, Silence, View};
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

/// The running judges and keepers. Each gives back its mask.
#[derive(Default)]
pub(super) struct Service {
    tasks: Vec<(CameraId, JoinHandle<Option<Kept>>)>,
    desks: BTreeMap<CameraId, Desk>,
}

/// Starts a judge for each camera. `engine` is [`events::Service::judges`](super::events::Service::judges); a judge that
/// ends before `stop` is cancelled is reported.
pub(super) fn start(
    cameras: impl IntoIterator<Item = Input>,
    engine: &mpsc::Sender<FromJudge>,
    stop: &CancelToken,
) -> Service {
    let mut desks = BTreeMap::new();
    let tasks = cameras.into_iter().map(|input| {
        let id = input.camera.clone();
        let (desk, requests) = Desk::new(input.home.clone());
        desks.insert(id.clone(), desk);
        let video = tell_of_video(id.clone(), input.view.reports.video(), engine.clone());
        let work = Box::pin(run(input, engine.clone(), requests));
        let work = watched(id.clone(), work, stop.clone());
        let both = async move {
            // In a task of its own: it goes on when the judge hangs, and ends with it.
            let mut beside = JoinSet::new();
            beside.spawn(video);
            work.await
        };
        (id, tokio::spawn(both))
    });
    let tasks = tasks.collect();
    Service { tasks, desks }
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

/// Tells the engine when video arrives after a silence, so that it knows how long nobody has judged it.
async fn tell_of_video(
    camera: CameraId,
    mut video: watch::Receiver<Intake>,
    engine: mpsc::Sender<FromJudge>,
) {
    let mut last = video.borrow_and_update().newest;
    while video.changed().await.is_ok() {
        let newest = video.borrow_and_update().newest;
        let waited = last
            .zip(newest)
            .map(|(last, newest)| newest.saturating_duration_since(last));
        last = newest;
        if waited.is_some_and(|waited| waited >= PAUSE) {
            let camera = camera.clone();
            if engine
                .send(FromJudge::VideoArrives { camera })
                .await
                .is_err()
            {
                return;
            }
        }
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
            None
        });
        Self {
            tasks: vec![(CameraId::new("cam-a").unwrap(), task)],
            ..Self::default()
        }
    }

    /// Holds the mask of a camera that is not analysed until `stop` is cancelled. Nothing judges its events.
    pub(super) fn keep(&mut self, input: Input, stop: &CancelToken) {
        let Input {
            camera,
            view,
            mask,
            home,
        } = input;
        let (desk, requests) = Desk::new(home.clone());
        let kept = Kept::new(camera.clone(), mask, home);
        let work = port::keep(kept, view.state, requests, stop.clone());
        let task = tokio::spawn(async move { Some(work.await) });
        self.desks.insert(camera.clone(), desk);
        self.tasks.push((camera, task));
    }

    /// The masks of all cameras started so far, for the routes. `counts` tells how the events of a camera ended.
    pub(super) fn port(
        &mut self,
        masks: Masks,
        counts: impl Fn(&CameraId) -> VerdictCounts + Send + Sync + 'static,
    ) -> MaskPort {
        MaskPort::new(Arc::new(std::mem::take(&mut self.desks)), masks, counts)
    }

    /// Waits for every task until `deadline`, and aborts those that overran it. They end when the analysis has. Then saves
    /// the masks, if there is time left: call it when the events are stored. A mask that is not saved is logged and does
    /// not count as an overrun.
    pub(super) async fn stop(self, deadline: Instant) -> bool {
        let (mut on_time, mut masks) = (true, Vec::new());
        for (id, task) in self.tasks {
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
            Box::pin(kept.finish(deadline)).await; // large: it holds the mask and the areas
        }
        on_time
    }
}

async fn run(input: Input, engine: mpsc::Sender<FromJudge>, mut asked: Requests) -> Kept {
    let (notices, mut told) = mpsc::channel(NOTICE_CAPACITY);
    let mut reports = input.view.reports.reader();
    let mut video = input.view.reports.video();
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
            // Before the reports: what a user was told to be changed holds for the next frame.
            done = judge.kept.job() => judge.take(done, &mut out),
            read = reports.next() => match read {
                Some(Read::Report(arrived)) => {
                    judge.video = reports.video();
                    judge.observe(&arrived, &mut out);
                    silent_at = Instant::now().checked_add(SILENCE);
                }
                Some(Read::Missed(reports)) => judge.missed(reports),
                None => return judge.kept,
            },
            // The decoder may end with the last video inside, and then no report says so.
            Ok(()) = video.changed(), if judge.lost.is_some() => {
                judge.video = *video.borrow_and_update();
                judge.check_loss(&mut out);
            }
            () = sleep_until(silent_at.unwrap_or_else(Instant::now)), if silent_at.is_some() => {
                judge.video = reports.video();
                silent_at = None;
                match reports.silence() {
                    Silence::Complete => judge.lose_video(&mut out),
                    Silence::Doubt => judge.doubt_loss(&mut out),
                    Silence::LookAgain(at) => silent_at = Some(at),
                }
            }
            Some(edit) = asked.edits.recv(), if judge.kept.is_free() => judge.kept.begin(edit),
            Some(view) = asked.views.recv() => {
                let _ = view.send(judge.look()); // it may have left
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
    /// When the last frame arrived, and when it was read.
    last: Option<(MonoMs, Instant)>,
    /// The video, as of the last report or silence.
    video: Intake,
    /// The video at the last loss, for as long as the engine relies on complete evidence. That is never so for an event
    /// that the camera reports.
    lost: Option<Intake>,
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
            last: None,
            video: Intake::default(),
            lost: None,
            lines: Lines::default(),
        }
    }

    /// The areas and the switch may be other ones after this, or not known any more. Then what was seen with the mask is in
    /// doubt; to say so again changes nothing.
    fn take(&mut self, done: Result<Done, JoinError>, out: &mut Vec<FromJudge>) {
        let ended = self.kept.take(done);
        self.events.heed_areas(self.kept.usable().areas());
        if !self.kept.is_used() {
            let mut found = Vec::new();
            self.events.doubt_mask(&mut found);
            self.tell(&found, out);
        }
        if let Some(ended) = ended {
            ended.tell(|| self.look());
        }
    }

    fn look(&self) -> edit::Look {
        port::judged(&self.kept, self.mode, *self.view.state.borrow())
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
        self.last = Some((at, Instant::now()));
        self.check_loss(out);
        // A warm-up says nothing about the picture. Everything else is a frame that was judged.
        let is_valid = !matches!(report.activity, Activity::WarmingUp);
        // The decoder may give its last frames only when it ends. They are judged, but no video has come back.
        let is_new = self
            .lost
            .is_none_or(|lost| lost.newest != self.video.newest);
        if !is_valid && !is_new {
            // Damaged, so nobody can judge that video.
            self.doubt_loss(out);
        }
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
        let is_due = self
            .renewed
            .is_none_or(|last| at.saturating_duration_since(last) >= RENEW_AFTER);
        if is_valid && is_due && is_new {
            (self.renewed, self.lost) = (Some(at), None);
            let camera = self.camera.clone();
            out.push(FromJudge::Analysed { camera, frame: at });
        }
    }

    /// Nothing comes any more, and everything that came was judged.
    fn lose_video(&mut self, out: &mut Vec<FromJudge>) {
        self.pass_time();
        let mut found = Vec::new();
        self.events.judge_last_frames(&mut found);
        self.events.lose_video(&mut found);
        self.lost = None;
        if found.iter().any(|judgement| judgement.is_complete) {
            self.lost = Some(self.video);
            // The next valid frame renews the lease whenever it arrived, which ends all this in the engine.
            self.renewed = None;
        }
        self.tell(&found, out);
    }

    /// Whatever waits for the end of a loss is shown if video went unseen since then.
    fn check_loss(&mut self, out: &mut Vec<FromJudge>) {
        let lost = self.lost.map(|lost| lost.frames);
        if lost.is_some_and(|frames| self.video.unseen_after >= Some(frames)) {
            self.doubt_loss(out);
        }
    }

    /// Video has arrived that nobody saw. Whatever waited for the end of a loss is shown.
    fn doubt_loss(&mut self, out: &mut Vec<FromJudge>) {
        if self.lost.take().is_some() {
            self.pass_time();
            let mut found = Vec::new();
            self.events.doubt_loss(&mut found);
            self.tell(&found, out);
        }
    }

    /// The time goes on though no frame says so.
    fn pass_time(&mut self) {
        if let Some((at, read)) = self.last {
            let since = u64::try_from(read.elapsed().as_millis()).unwrap_or(u64::MAX);
            self.events
                .pass_time(at.saturating_add(DurationMs::from_millis(since)));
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
                judgement: *judgement,
            });
        }
    }

    fn mask_use(&self) -> &'static str {
        // Before the first frame it does not matter which mask it is.
        self.kept.text(self.mode.unwrap_or(Mode::Day))
    }
}
