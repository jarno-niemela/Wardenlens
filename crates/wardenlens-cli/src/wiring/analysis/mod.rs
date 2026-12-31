//! The video analysis of `serve` (ADR 0017 sections 1, 2, 3 and 9): what moves in the sub stream of each camera.
//!
//! ```text
//! sub hub --subscription--> decoder child --frames--> MotionAnalyser --reports--> ring of 10 s --> readers (`wiring::judge`)
//! ```
//!
//! One task per camera. It joins the sub session that live view uses too, supervises one decoder child
//! ([`supervise`]) and keeps the latest [reports](Reports) and the [`State`] of the camera.
//! Nothing here judges an event or learns a mask.
//!
//! **What it can disturb.** Nothing waits for this task: the hub never waits for a subscriber, and the reports go
//! into a ring. When the analysis is too slow, its own subscription ends. The one thing it takes is the second
//! session of the camera; [`feed`] says when it asks for that and when it gives it back.
//!
//! **How many children.** At most one per camera: [`supervise`] reaps a child before
//! it starts the next. The waits after a failure belong to the camera, so one that fails all the time costs the
//! others nothing. There is no limit over all cameras. The launcher limits their threads together, and a child
//! that finds no room ends and is tried again.
//!
//! **Stop.** With the service's ingest token. The task then kills and reaps its child before it ends. One that
//! overruns the deadline is aborted, and the child is killed all the same.

mod feed;
mod history;
mod status;
#[cfg(test)]
mod tests;

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::connection::ConnectionState;
use wardenlens_core::motion::{Activity, Frame, FrameTime, KeptReport, MotionAnalyser};
use wardenlens_core::time::{DurationMs, MonoMs, MonotonicClock};
use wardenlens_decode::{Decoder, DecoderCommand, DecoderEvent, supervise};
use wardenlens_ingest::CancelToken;

use self::feed::Feed;
#[cfg(not(test))]
use self::history::Writer;
pub(crate) use self::history::{Arrived, PAUSE, Read, Reports, Silence};
#[cfg(test)]
pub(crate) use self::history::{Reader, Writer};
pub(crate) use self::status::State;
use self::status::{Reason, Status};
use super::live::SubCamera;
use super::within;

/// A warm-up takes 5 s. After this long the log says that it does not end.
const LONG_WARM_UP: Duration = Duration::from_mins(1);

/// How the analysis runs; tests shrink the time.
#[derive(Clone)]
pub(crate) struct Tuning {
    /// Starts the decoder; `None` when the path of this program is not known.
    pub(crate) decoder: Option<DecoderCommand>,
    /// How long the main stream must run before the sub stream is asked for ([`feed::SETTLED`]).
    pub(crate) settled: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            decoder: None,
            settled: feed::SETTLED,
        }
    }
}

/// One camera, as [`start`] gets it.
pub(super) struct Input {
    pub(super) id: CameraId,
    /// `None`: it has no sub stream.
    pub(super) sub: Option<SubCamera>,
    /// The state of its main stream.
    pub(super) main: watch::Receiver<ConnectionState>,
}

/// What the rest of the service sees of the analysis of one camera.
#[derive(Debug, Clone)]
pub(crate) struct View {
    pub(crate) state: watch::Receiver<State>,
    pub(crate) reports: Reports,
}

/// The running analysis of all cameras.
pub(super) struct Service {
    pub(super) views: Vec<(CameraId, View)>,
    tasks: Vec<(CameraId, JoinHandle<()>)>,
}

/// Starts the analysis of `cameras`, unless it is not `enabled`; then no sub session is opened and no child started.
///
/// `clock` must be the one of the event sources and the engine, which compare the arrival times with their own.
pub(super) fn start<C>(
    cameras: impl IntoIterator<Item = Input>,
    enabled: bool,
    tuning: &Tuning,
    clock: &C,
    cancel: &CancelToken,
) -> Service
where
    C: MonotonicClock + Clone + Send + Sync + 'static,
{
    let mut service = Service {
        views: Vec::new(),
        tasks: Vec::new(),
    };
    if !enabled {
        tracing::info!("the video analysis is off (analysis.enabled); all events are shown");
    }
    for Input { id, sub, main } in cameras {
        let (status, state) = Status::new(id.clone(), State::SourceDown);
        let view = |reports| service.views.push((id.clone(), View { state, reports }));
        let (sub, decoder) = match (enabled, sub, &tuning.decoder) {
            (false, ..) => {
                view(Reports::none());
                status.set_quietly(State::Disabled);
                continue;
            }
            (_, None, _) => {
                view(Reports::none());
                let why = "no sub stream is registered";
                status.set(State::NoSubStream, Reason::Text(why), why);
                continue;
            }
            (_, _, None) => {
                view(Reports::none());
                let why = "its launcher is not known";
                status.set(State::DecoderMissing, Reason::Text(why), why);
                continue;
            }
            (_, Some(sub), Some(decoder)) => (sub, decoder.clone()),
        };
        let feed = Feed::new(
            id.clone(),
            sub,
            main,
            (decoder.clone(), tuning.settled),
            status,
        );
        let feed = Arc::new(feed);
        let source = Arc::clone(&feed);
        let decoder = supervise(decoder, clock.clone(), move || Arc::clone(&source).open());
        let (writer, reports) = Writer::new_of(decoder.0.intake());
        view(reports);
        let work = run(feed, decoder, writer, cancel.clone());
        service.tasks.push((id, tokio::spawn(work)));
    }
    service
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
        Self {
            views: Vec::new(),
            tasks: vec![(CameraId::new("cam-a").unwrap(), task)],
        }
    }

    /// The cameras that are analysed. The others have a view too, which only says why not.
    pub(super) fn analysed(&self) -> impl Iterator<Item = &(CameraId, View)> {
        let has_task = |id| self.tasks.iter().any(|(of, _)| of == id);
        self.views.iter().filter(move |(id, _)| has_task(id))
    }

    /// The other ones.
    pub(super) fn not_analysed(&self) -> impl Iterator<Item = &(CameraId, View)> {
        let has_task = |id| self.tasks.iter().any(|(of, _)| of == id);
        self.views.iter().filter(move |(id, _)| !has_task(id))
    }

    /// Waits for every task until `deadline`, and aborts those that overran it. Their stop has begun with the
    /// token. `false` if one overran.
    pub(super) async fn stop(self, deadline: Instant) -> bool {
        let mut on_time = true;
        for (id, task) in self.tasks {
            let abort = task.abort_handle();
            if within(deadline, task).await.is_none() {
                on_time = false;
                tracing::error!(camera = %id, "the analysis did not stop in time");
            }
            abort.abort();
        }
        on_time
    }
}

/// The analysis of one camera until `cancel`. When it returns, its child is dead and reaped.
async fn run(
    feed: Arc<Feed>,
    (mut frames, work): (Decoder, impl Future<Output = ()>),
    reports: Writer,
    cancel: CancelToken,
) {
    let mut work = pin!(work);
    let is_over = tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        // Before the work, so that the work never goes on with what the camera has taken back.
        () = feed.follow() => false,
        () = &mut work => true,
        () = analyse(&mut frames, feed.status(), &feed, &reports) => false,
    };
    drop(frames);
    if !is_over {
        // It ends because nobody wants the frames any more, after it has reaped the child.
        work.await;
    }
}

/// Turns the frames into reports. Ends only if the analyser itself fails.
async fn analyse(frames: &mut Decoder, status: &Status, feed: &Feed, reports: &Writer) {
    let mut analyser = Box::new(MotionAnalyser::new());
    let mut warm_up_since = None;
    while let Some(event) = frames.next().await {
        let frame = match event {
            DecoderEvent::Frame(frame) => frame,
            DecoderEvent::Ended(ended) => {
                // The analyser finds the new session by itself: the media time starts again.
                feed.ended(&ended);
                warm_up_since = None;
                continue;
            }
            _ => continue,
        };
        let (at, damaged) = (frame.arrival, frame.damaged);
        let work = move || {
            let report = push(&mut analyser, &frame)?;
            Some((analyser, report))
        };
        let Some((back, is_warm_up)) = report_on(at, work, reports).await else {
            // A bug, not something the camera can do. It is not tried again, so it cannot fill the log.
            let why = "the analysis of a frame failed; it is off until the next start";
            status.set(State::DecoderFailed, Reason::Text(why), why);
            return;
        };
        analyser = back;
        // The decoder still puts out what it held back when the lease was given up. The state is that of the give-up
        // then, for the whole rest. Nothing can come between this look and the change of the state: both run without
        // a wait, in the task that gives up too.
        if !feed.has_lease() {
            continue;
        }
        if !is_warm_up {
            warm_up_since = None;
            status.set(State::Analysing, Reason::Text(""), "");
            continue;
        }
        status.set_quietly(State::WarmingUp);
        if warm_up_since.get_or_insert_with(Instant::now).elapsed() >= LONG_WARM_UP {
            let why = if damaged {
                "the decoder finds damage in the video again and again"
            } else {
                "the video has gaps or a long delay again and again"
            };
            status.set(State::WarmingUp, Reason::Text(why), why);
        }
    }
}

/// Does the `work` for the frame that arrived at `at`, and puts out its report; the second value says whether that is a
/// warm-up. Until then, and for good if the work fails, every reader knows that a frame has no report.
async fn report_on<A: Send + 'static>(
    at: MonoMs,
    work: impl FnOnce() -> Option<(A, KeptReport)> + Send + 'static,
    reports: &Writer,
) -> Option<(A, bool)> {
    reports.expect();
    // About 2 ms: not on a thread that serves connections.
    let (analyser, report) = tokio::task::spawn_blocking(work).await.ok().flatten()?;
    let is_warm_up = matches!(report.report().activity, Activity::WarmingUp);
    reports.push(Arrived { at, report });
    Some((analyser, is_warm_up))
}

/// `None` only for a picture of the wrong size, which the decoder never gives.
fn push(analyser: &mut MotionAnalyser, frame: &wardenlens_decode::Frame) -> Option<KeptReport> {
    // Such a picture may be a repeat, or made up of parts of an older one: it must not count as calm. A damaged one is
    // marked in this way too.
    if frame.after_gap {
        analyser.restart();
    }
    let time = FrameTime {
        media: DurationMs::from_millis(u64::try_from(frame.media.as_millis()).ok()?),
        arrival: frame.arrival,
    };
    let picture = Frame::try_from(frame.yuv420p()).ok()?;
    Some(analyser.push(picture, time).into())
}
