//! Plays recorded files through the decoder and the analyser of the service.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc::channel;
use wardenlens_core::motion::{self, FrameTime, MotionAnalyser, Report};
use wardenlens_core::time::{DurationMs, UnixMs};
use wardenlens_decode::{DecodeEnd, DecoderCommand};

use super::RunError;
use super::account::{Account, Ending};
use super::feed;
use super::input::Segment;
use super::reader::{self, Piece};

const PROGRESS_EVERY: Duration = Duration::from_secs(10);
/// Ctrl-C in a terminal ends the decoder as well, and its end can be seen before the signal. So the end of a decoder is
/// taken for a failure only after so long without one.
const SIGNAL_MARGIN: Duration = Duration::from_millis(100);

/// A frame as the analysis sees it.
pub(super) struct Shown<'a> {
    pub(super) report: &'a Report<'a>,
    /// Its arrival on the wall clock of the recording.
    pub(super) at: i64,
    /// The decoder has complained about its video.
    pub(super) is_damaged: bool,
    /// See [`motion::Frame::colour`].
    pub(super) colour: u32,
}

/// A part of the wall clock. The GOPs that reach into it are played, whole ones, from a keyframe on.
#[derive(Debug, Clone, Copy)]
pub(super) struct Window {
    pub(super) from: i64,
    pub(super) until: i64,
}

impl Window {
    /// Gives to `send` what is played, until the window ends or `send` says no.
    pub(super) fn cut(self, mut send: impl FnMut(Piece) -> bool) -> impl FnMut(Piece) -> bool {
        let mut has_begun = false;
        move |piece| {
            let begin = match &piece {
                Piece::Gop(gop) => gop.end.saturating_sub(gop.ms),
                Piece::Hole(hole) => hole.from,
                Piece::Twice(_) => return true,
            };
            if begin > self.until {
                return false;
            }
            if let Piece::Gop(gop) = &piece {
                has_begun |= gop.end > self.from && gop.starts_with_keyframe();
                if !has_begun {
                    return true;
                }
            }
            send(piece)
        }
    }
}

/// Plays files, and knows how fast.
pub(crate) struct Player {
    command: DecoderCommand,
    stop: Arc<AtomicBool>,
    started: Instant,
    shown: Instant,
    frames: u64,
}

impl Player {
    /// It ends early once `stop` is set.
    pub(crate) fn new(command: DecoderCommand, stop: Arc<AtomicBool>) -> Self {
        Self {
            command,
            stop,
            started: Instant::now(),
            shown: Instant::now(),
            frames: 0,
        }
    }

    pub(super) fn stop(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Plays files, or what they have in `window`, and gives each frame to `on_frame`. Returns where the time went.
    pub(super) async fn play(
        &mut self,
        name: &str,
        segments: Vec<Segment>,
        window: Option<Window>,
        mut on_frame: impl FnMut(&Shown<'_>),
    ) -> Result<Account, RunError> {
        let mut account = Account::new(segments.first().map_or(0, |first| first.start));
        let (sender, mut pieces) = channel(2);
        let stop = Arc::clone(&self.stop);
        // It ends by itself when `pieces` is dropped.
        let reader = tokio::task::spawn_blocking(move || {
            let send = |piece| !stop.load(Ordering::Relaxed) && sender.blocking_send(piece).is_ok();
            match window {
                Some(window) => reader::play(&segments, &stop, window.cut(send)),
                None => reader::play(&segments, &stop, send),
            }
        });
        let mut analyser = MotionAnalyser::new();
        let mut next = None;
        while !self.is_stopped() {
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
                on_frame(&Shown {
                    report: &report,
                    at,
                    is_damaged: frame.damaged,
                    colour: picture.colour(),
                });
                self.frames = self.frames.saturating_add(1);
                if self.shown.elapsed() >= PROGRESS_EVERY {
                    self.shown = Instant::now();
                    let at = UnixMs::new(at).map_or(String::new(), UnixMs::to_utc_text);
                    let speed = speed(self.frames, self.started.elapsed());
                    tracing::info!(camera = name, at, times_real_time = speed, "playing");
                }
            })
            .await;
            if session.failure.is_some() && !self.is_stopped() {
                tokio::time::sleep(SIGNAL_MARGIN).await;
            }
            let ending = if self.is_stopped() {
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
                    return Err(RunError::Decoder(ended));
                }
                tracing::warn!(camera = name, "a decoder session failed: {ended}");
            }
            next = session.next;
        }
        drop(pieces);
        reader.await.map_err(RunError::Reader)?;
        Ok(account)
    }

    pub(super) fn speed(&self) -> Value {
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
