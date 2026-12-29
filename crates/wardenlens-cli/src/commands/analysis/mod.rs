//! `wardenlens analysis measure`: recorded files through the product's own analysis (ADR 0017 section 10).
//!
//! ```text
//! files -> reader (a thread) -> feed -> decoder child in its sandbox -> MotionAnalyser -> MotionMask -> report
//! ```
//!
//! Between the parts wait at most two GOPs and a second of video, so days of files need no more memory than one.
//!
//! Recordings are only read, without the index and without a lock.

mod account;
mod feed;
mod input;
mod measure;
mod reader;
mod report;
#[cfg(test)]
mod tests;

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::channel;
use wardenlens_core::motion::{self, FrameTime, MotionAnalyser, MotionMask, Report};
use wardenlens_core::time::{DurationMs, UnixMs};
use wardenlens_decode::{DecodeEnd, DecoderCommand, Ended, RelativePath};

use self::account::{Account, Ending};
use self::input::{CameraFiles, InputError, Segment};
use self::measure::Measures;
use super::{Context, report_error};
use crate::args::{AnalysisCommand, MeasureArgs};

const PROGRESS_EVERY: Duration = Duration::from_secs(10);
/// Ctrl-C in a terminal ends the decoder as well, and its end can be seen before the signal. So the end of a decoder is
/// taken for a failure only after so long without one.
const SIGNAL_MARGIN: Duration = Duration::from_millis(100);

#[derive(Debug, thiserror::Error)]
enum MeasureError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("the decoder: {0}")]
    DecoderPath(#[from] RelativePath),
    #[error("cannot run the decoder: {0}")]
    Decoder(Ended),
    #[error("the reader of the recordings stopped by a fault of this program")]
    Reader(#[source] tokio::task::JoinError),
    #[error("i/o failed during {op}")]
    Io {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
}

pub(crate) fn execute(cmd: &AnalysisCommand, ctx: &Context<'_>) -> ExitCode {
    let AnalysisCommand::Measure(args) = cmd;
    match run(args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            report_error(&e, ctx.log_format);
            ExitCode::FAILURE
        }
    }
}

/// Returns whether everything was played.
fn run(args: &MeasureArgs) -> Result<bool, MeasureError> {
    let io = |op| move |source| MeasureError::Io { op, source };
    let launcher = std::env::current_exe().map_err(io("the search for this program"))?;
    let command = DecoderCommand::new(launcher, &args.decoder)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(io("the start of the runtime"))?;
    // Before the signals are handled: until then they end the program, also while it waits for a list from a pipe.
    let cameras = input::file_list(&input::read(&args.files, "the file list")?)?;
    let report = runtime.block_on(async {
        let stop = Arc::new(AtomicBool::new(false));
        let (mut interrupt, mut terminate) = (
            signal(SignalKind::interrupt()).map_err(io("the set-up of signals"))?,
            signal(SignalKind::terminate()).map_err(io("the set-up of signals"))?,
        );
        let flag = Arc::clone(&stop);
        tokio::spawn(async move {
            tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
            flag.store(true, Ordering::Relaxed);
        });
        Box::pin(measure(cameras, command, stop)).await
    })?;
    let text = if args.json {
        format!("{report}\n")
    } else {
        report::text(&report)
    };
    let mut out = std::io::stdout().lock();
    let printed = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    printed.map_err(io("the output of the report"))?;
    Ok(report.get("complete") == Some(&Value::Bool(true)))
}

async fn measure(
    cameras: Vec<CameraFiles>,
    command: DecoderCommand,
    stop: Arc<AtomicBool>,
) -> Result<Value, MeasureError> {
    let mut player = Player {
        command,
        stop,
        started: Instant::now(),
        shown: Instant::now(),
        frames: 0,
    };
    let mut reports = Vec::new();
    for camera in cameras {
        reports.push(Box::pin(player.camera(camera)).await?);
    }
    Ok(json!({
        "complete": !player.stop.load(Ordering::Relaxed),
        "speed": player.speed(),
        "cameras": reports,
    }))
}

/// Plays files, and knows how fast.
struct Player {
    command: DecoderCommand,
    stop: Arc<AtomicBool>,
    started: Instant,
    shown: Instant,
    frames: u64,
}

impl Player {
    async fn camera(&mut self, camera: CameraFiles) -> Result<Value, MeasureError> {
        let files = camera.segments.len();
        let (mut mask, mut measures) = (MotionMask::new(), Measures::default());
        let learn = |report: &Report<'_>, at: i64, is_damaged: bool| {
            let end = mask.observe(report);
            measures.observe((report, at), is_damaged, &mask, end);
        };
        let account = self.play(&camera.name, camera.segments, learn).await?;
        let mut report = account.json();
        if let Value::Object(fields) = &mut report {
            fields.insert("camera".to_owned(), camera.name.into());
            fields.insert("files".to_owned(), files.into());
            fields.insert("learning".to_owned(), measures.json());
        }
        Ok(report)
    }

    /// Plays files and gives the report of each frame to `on_report` with its arrival and
    /// whether its video is damaged. Returns where the time went.
    async fn play(
        &mut self,
        name: &str,
        segments: Vec<Segment>,
        mut on_report: impl FnMut(&Report<'_>, i64, bool),
    ) -> Result<Account, MeasureError> {
        let mut account = Account::new(segments.first().map_or(0, |first| first.start));
        let (sender, mut pieces) = channel(2);
        let stop = Arc::clone(&self.stop);
        // It ends by itself when `pieces` is dropped.
        let reader = tokio::task::spawn_blocking(move || {
            let send = |piece| !stop.load(Ordering::Relaxed) && sender.blocking_send(piece).is_ok();
            reader::play(&segments, &stop, send);
        });
        let mut analyser = MotionAnalyser::new();
        let mut next = None;
        while !self.stop.load(Ordering::Relaxed) {
            let piece = match next.take() {
                Some(piece) => piece,
                None => match pieces.recv().await {
                    Some(piece) => piece,
                    None => break,
                },
            };
            let Some(gop) = account.pass(piece) else {
                continue;
            };
            analyser.restart();
            let session = feed::session(&self.command, gop, &mut pieces, &self.stop, |frame| {
                if frame.after_gap {
                    analyser.restart();
                }
                // The crate of the decoder gives frames of exactly this size.
                let Ok(picture) = motion::Frame::try_from(frame.yuv420p()) else {
                    return;
                };
                let media = u64::try_from(frame.media.as_millis()).unwrap_or(u64::MAX);
                let (media, arrival) = (DurationMs::from_millis(media), frame.arrival);
                let report = analyser.push(picture, FrameTime { media, arrival });
                let at = i64::try_from(arrival.as_millis()).unwrap_or(i64::MAX);
                on_report(&report, at, frame.damaged);
                self.frames = self.frames.saturating_add(1);
                if self.shown.elapsed() >= PROGRESS_EVERY {
                    self.shown = Instant::now();
                    let at = UnixMs::new(at).map_or(String::new(), UnixMs::to_utc_text);
                    let speed = speed(self.frames, self.started.elapsed());
                    tracing::info!(camera = name, at, times_real_time = speed, "measuring");
                }
            })
            .await;
            if session.failure.is_some() && !self.stop.load(Ordering::Relaxed) {
                tokio::time::sleep(SIGNAL_MARGIN).await;
            }
            let ending = if self.stop.load(Ordering::Relaxed) {
                Ending::Stopped
            } else if session.failure.is_some() {
                Ending::Failed
            } else {
                Ending::Done
            };
            account.session(&session, ending);
            if let Some(ended) = session.failure.filter(|_| ending == Ending::Failed) {
                use DecodeEnd::{Io, ProgramMissing, SandboxUnavailable};
                // One that did run is no reason to lose the report.
                if self.frames == 0
                    && matches!(ended.cause, ProgramMissing | SandboxUnavailable | Io { .. })
                {
                    return Err(MeasureError::Decoder(ended));
                }
                tracing::warn!(camera = name, "a decoder session failed: {ended}");
            }
            next = session.next;
        }
        drop(pieces);
        reader.await.map_err(MeasureError::Reader)?;
        Ok(account)
    }

    fn speed(&self) -> Value {
        let elapsed = self.started.elapsed();
        json!({
            "video_s": self.frames / 5,
            "elapsed_s": elapsed.as_secs(),
            "times_real_time": speed(self.frames, elapsed),
        })
    }
}

#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "a count of frames far below 2^52, for people to read"
)]
fn speed(frames: u64, elapsed: Duration) -> f64 {
    (frames as f64 / 5.0 / elapsed.as_secs_f64().max(0.001) * 10.0).round() / 10.0
}
