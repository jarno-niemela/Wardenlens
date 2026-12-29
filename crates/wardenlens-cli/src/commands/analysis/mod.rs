//! `wardenlens analysis measure`: recorded files through the product's own analysis (ADR 0017 section 10).
//!
//! ```text
//! files -> reader (a thread) -> feed -> decoder child in its sandbox -> MotionAnalyser -> MotionMask -> report
//! ```
//!
//! Between the parts wait at most two GOPs and a second of video, so days of files need no more memory than one.
//!
//! Recordings are only read, without the index and without a lock.

mod feed;
mod input;
mod measure;
mod reader;
mod report;
#[cfg(test)]
mod tests;

use std::io::Write as _;
use std::path::Path;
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

use self::input::{CameraFiles, InputError, Segment};
use self::measure::Measures;
use self::reader::{Gop, Hole, Piece};
use super::{Context, report_error};
use crate::args::{AnalysisCommand, MeasureArgs};

const PROGRESS_EVERY: Duration = Duration::from_secs(10);
/// The last frame comes at most 1 s before the last picture. If there is more video after it, it was not decoded.
const MOST_AT_THE_END_MS: i64 = 2000;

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
        Box::pin(measure(&args.files, command, stop)).await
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
    list: &Path,
    command: DecoderCommand,
    stop: Arc<AtomicBool>,
) -> Result<Value, MeasureError> {
    let cameras = input::file_list(&input::read(list, "the file list")?)?;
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
        let holes = self.play(&camera.name, camera.segments, learn).await?;
        Ok(json!({
            "camera": camera.name,
            "files": files,
            "not_played": report::holes(&holes),
            "learning": measures.json(),
        }))
    }

    /// Plays files and gives the report of each frame to `on_report` with its arrival and
    /// whether its video is damaged. Returns what is missing.
    async fn play(
        &mut self,
        name: &str,
        segments: Vec<Segment>,
        mut on_report: impl FnMut(&Report<'_>, i64, bool),
    ) -> Result<Vec<Hole>, MeasureError> {
        let (sender, mut pieces) = channel(2);
        let stop = Arc::clone(&self.stop);
        // It ends by itself when `pieces` is dropped.
        let reader = tokio::task::spawn_blocking(move || {
            let send = |piece| !stop.load(Ordering::Relaxed) && sender.blocking_send(piece).is_ok();
            reader::play(&segments, &stop, send);
        });
        let mut analyser = MotionAnalyser::new();
        let mut losses = Losses::default();
        let mut next = None;
        loop {
            let piece = match next.take() {
                Some(piece) => piece,
                None => match pieces.recv().await {
                    Some(piece) => piece,
                    None => break,
                },
            };
            let Some(gop) = losses.pass(piece) else {
                continue;
            };
            let mut latest = gop.start();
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
                latest = i64::try_from(arrival.as_millis()).unwrap_or(i64::MAX);
                on_report(&report, latest, frame.damaged);
                self.frames = self.frames.saturating_add(1);
                if self.shown.elapsed() >= PROGRESS_EVERY {
                    self.shown = Instant::now();
                    let at = UnixMs::new(latest).map_or(String::new(), UnixMs::to_utc_text);
                    let speed = speed(self.frames, self.started.elapsed());
                    tracing::info!(camera = name, at, times_real_time = speed, "measuring");
                }
            })
            .await;
            next = losses.session(session, latest, self.frames > 0)?;
        }
        drop(pieces);
        reader.await.map_err(MeasureError::Reader)?;
        Ok(losses.finish())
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

/// What was not played: told by the reader, or not decoded.
#[derive(Default)]
struct Losses {
    holes: Vec<Hole>,
    /// From here on a decoder gave nothing. The hole ends where the next one starts.
    broken: Option<i64>,
    /// The last picture that a decoder got or should have got.
    last: i64,
}

impl Losses {
    /// Takes the next piece and returns the video that a new decoder can start with.
    fn pass(&mut self, piece: Piece) -> Option<Gop> {
        if let Piece::Gop(gop) = &piece {
            self.last = gop.pictures.last().map_or(self.last, |(at, _)| *at);
        }
        match piece {
            // A decoder can only start at a keyframe.
            Piece::Gop(gop) if self.broken.is_some() && !gop.starts_with_keyframe() => None,
            Piece::Gop(gop) => {
                self.end_broken(gop.start());
                Some(gop)
            }
            Piece::Hole(hole) => {
                self.end_broken(hole.from);
                self.holes.push(hole);
                None
            }
        }
    }

    fn end_broken(&mut self, to: i64) {
        if let Some(from) = self.broken.take() {
            let (to, why) = (to.max(from), "decoder_failed");
            self.holes.push(Hole { from, to, why });
        }
    }

    /// Takes the end of a session whose last frame was at `latest`, and returns what comes after it. An error if no
    /// decoder can run here at all; one that did run (`has_worked`) is no reason to lose the report.
    fn session(
        &mut self,
        session: feed::Session,
        latest: i64,
        has_worked: bool,
    ) -> Result<Option<Piece>, MeasureError> {
        use DecodeEnd::{Io, ProgramMissing, SandboxUnavailable};
        self.last = self.last.max(session.fed_until);
        if let Some(ended) = session.failure {
            let cannot_run = matches!(ended.cause, ProgramMissing | SandboxUnavailable | Io { .. });
            if cannot_run && !has_worked {
                return Err(MeasureError::Decoder(ended));
            }
            tracing::warn!("a decoder session failed: {ended}");
            self.broken = Some(latest);
        } else if session.fed_until.saturating_sub(latest) > MOST_AT_THE_END_MS {
            tracing::warn!("the decoder gave no frames for the last video it got");
            self.broken = Some(latest);
            self.end_broken(session.fed_until);
        }
        Ok(session.next)
    }

    fn finish(mut self) -> Vec<Hole> {
        self.end_broken(self.last);
        self.holes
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
