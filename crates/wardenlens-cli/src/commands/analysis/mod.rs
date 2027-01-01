//! `wardenlens analysis`: recorded files through the product's own analysis (ADR 0017 section 10).
//!
//! ```text
//! files -> reader (a thread) -> feed -> decoder child in its sandbox -> MotionAnalyser -> measure: MotionMask -> report
//!                                                                                      -> replay: masks, MotionJudge -> score
//! ```
//!
//! Between the parts wait at most two GOPs and a second of video, so days of files need no more memory than one.
//!
//! Recordings are only read, without the index and without a lock.

mod account;
mod areas_file;
// What a caller outside needs to have one event judged: `event::judge`, `player::Player` and `input::Segment`.
pub(crate) mod event;
mod feed;
pub(crate) mod input;
mod labels;
mod mask_file;
mod measure;
pub(crate) mod player;
mod reader;
mod replay;
mod report;
mod score;
mod taught;
#[cfg(test)]
mod tests;

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use tokio::signal::unix::{SignalKind, signal};
use wardenlens_core::motion::{MaskBytesError, MotionMask};
use wardenlens_decode::{DecoderCommand, Ended, RelativePath};

use self::areas_file::AreasFileError;
use self::input::{CameraFiles, InputError};
use self::mask_file::MaskFileError;
use self::measure::Measures;
use self::player::Player;
use super::{Context, report_error};
use crate::args::AnalysisCommand;

#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error(transparent)]
    MaskFile(#[from] MaskFileError),
    #[error(transparent)]
    AreasFile(#[from] AreasFileError),
    #[error("the learned mask cannot be used")]
    Mask(#[from] MaskBytesError),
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
    match run(cmd) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            report_error(&e, ctx.log_format);
            ExitCode::FAILURE
        }
    }
}

/// What the user asked for, with all he named already read.
enum Work {
    Measure(Vec<CameraFiles>),
    Replay(replay::Plan),
}

/// Returns whether everything was played.
fn run(cmd: &AnalysisCommand) -> Result<bool, RunError> {
    let io = |op| move |source| RunError::Io { op, source };
    let (args, replay) = match cmd {
        AnalysisCommand::Measure(args) => (args, None),
        AnalysisCommand::Replay(args) => (&args.play, Some(args)),
    };
    let launcher = std::env::current_exe().map_err(io("the search for this program"))?;
    let command = DecoderCommand::new(launcher, &args.decoder)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(io("the start of the runtime"))?;
    // Before the signals are handled: until then they end the program, also while it waits for a list from a pipe.
    let cameras = input::file_list(&input::read(&args.files, "the file list")?)?;
    let work = match replay {
        Some(args) => Work::Replay(replay::Plan::new(args, cameras)?),
        None => Work::Measure(cameras),
    };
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
        match work {
            Work::Measure(cameras) => Box::pin(measure(cameras, command, stop)).await,
            Work::Replay(plan) => Box::pin(replay::replay(plan, command, stop)).await,
        }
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
) -> Result<Value, RunError> {
    let mut player = Player::new(command, stop);
    let mut reports = Vec::new();
    for camera in cameras {
        reports.push(Box::pin(measured(&mut player, camera)).await?);
    }
    Ok(json!({
        "complete": !player.is_stopped(),
        "speed": player.speed(),
        "cameras": reports,
    }))
}

async fn measured(player: &mut Player, camera: CameraFiles) -> Result<Value, RunError> {
    let files = camera.segments.len();
    let (mut mask, mut measures) = (MotionMask::new(), Measures::default());
    let account = player
        .play(&camera.name, camera.segments, None, |shown| {
            let end = mask.observe(shown.report);
            measures.observe((shown.report, shown.at), shown.is_damaged, &mask, end);
            if !shown.is_damaged {
                measures.picture(shown.report, shown.colour);
            }
        })
        .await?;
    let mut report = account.json();
    if let Value::Object(fields) = &mut report {
        fields.insert("camera".to_owned(), camera.name.into());
        fields.insert("files".to_owned(), files.into());
        fields.insert("learning".to_owned(), measures.json());
    }
    Ok(report)
}
