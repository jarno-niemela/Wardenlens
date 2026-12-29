//! Recorded video through the decoder of the service, faster than it was filmed.
//!
//! The supervisor compares the arrival of the video with its media time, and how far the decoder is behind the video
//! it was fed. Live video that comes too fast, or frames that come out late, are marked and start a warm-up (ADR 0017
//! section 2). Two things keep a replay from looking like that:
//!
//! * **The clock is the recording's.** It shows when each picture arrived back then.
//! * **The feed waits for the frames.** It is never more than [`LEAD_MS`] ahead of them.

use std::collections::VecDeque;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc::Receiver;
use tokio::sync::watch;
use tokio::time::timeout;
use wardenlens_core::live::{
    LiveEndReason, LiveError, LiveFragment, LiveInit, LiveItem, LiveSubscription,
};
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{DecodeEnd, DecoderCommand, DecoderEvent, Ended, Frame, supervise};

use super::reader::{Gop, Piece};

/// ffmpeg needs up to 0.3 s of video after a frame before it gives it, at 5 pictures per second and more, and 0.8 s
/// at one (measured with 8.0.1, one picture at a time). A frame is late when its delay is over 1 s more than the
/// least one, so 1 s is the most that can never be.
const LEAD_MS: u64 = 1000;
/// Without a frame for this long the decoder needs more video than that.
const STARVED: Duration = Duration::from_secs(1);
/// Frames of a session from which its delay is known. It stays the same then (ADR 0017 section 2, "delay").
const KNOWN_AFTER: u64 = 25;
const MOST_LEAD_MS: u64 = 2000;
const FRAME_MS: u64 = 200;
const TICKS_PER_MS: u64 = 90;

/// What the parts of a session share.
struct Shared {
    now: AtomicU64,
    /// Frames that the consumer has taken.
    frames: watch::Sender<u64>,
    /// The piece that ended the session, for the next one.
    next: Mutex<Option<Piece>>,
}

/// The arrival time of the picture that is fed.
struct RecordedClock<'a>(&'a Shared);

impl MonotonicClock for RecordedClock<'_> {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.now.load(Ordering::Relaxed))
    }
}

struct Feed<'a> {
    init: LiveInit,
    pictures: VecDeque<(i64, LiveFragment)>,
    pieces: &'a mut Receiver<Piece>,
    shared: &'a Shared,
    frames: watch::Receiver<u64>,
    /// The media time of the first picture, in ticks.
    zero: Option<u64>,
    lead_ms: u64,
    /// More lead, until the next frame comes.
    extra_ms: u64,
    /// The user ends the run.
    stop: &'a AtomicBool,
}

impl LiveSubscription for Feed<'_> {
    fn init(&self) -> &LiveInit {
        &self.init
    }

    async fn next(&mut self) -> LiveItem {
        while self.pictures.is_empty() {
            match self.pieces.recv().await {
                Some(Piece::Gop(gop)) if !gop.is_new => self.pictures.extend(gop.pictures),
                next => {
                    let mut place = self
                        .shared
                        .next
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    *place = next;
                    return LiveItem::End(LiveEndReason::Shutdown);
                }
            }
        }
        let Some((at, picture)) = self.pictures.pop_front() else {
            return LiveItem::End(LiveEndReason::Shutdown);
        };
        let zero = *self.zero.get_or_insert(picture.tfdt);
        self.wait_for_frames(picture.tfdt.saturating_sub(zero) / TICKS_PER_MS)
            .await;
        if self.is_stopped() {
            return LiveItem::End(LiveEndReason::Shutdown);
        }
        let at = u64::try_from(at).unwrap_or(0);
        self.shared.now.store(at, Ordering::Relaxed);
        LiveItem::Fragment(picture)
    }
}

impl Feed<'_> {
    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Until the frames are close enough behind the picture at `media_ms`.
    async fn wait_for_frames(&mut self, media_ms: u64) {
        loop {
            let frames = *self.frames.borrow_and_update();
            let shown = frames.saturating_mul(FRAME_MS);
            let ahead = media_ms.saturating_sub(shown);
            if self.is_stopped() || ahead <= self.lead_ms.saturating_add(self.extra_ms) {
                return;
            }
            // A decoder that says nothing gets the video all the same: it may not be able to decode this part.
            match timeout(STARVED, self.frames.changed()).await {
                Ok(_) => {
                    if frames < KNOWN_AFTER {
                        let needed = self.lead_ms.saturating_add(self.extra_ms);
                        self.lead_ms = needed.min(MOST_LEAD_MS);
                    }
                    self.extra_ms = 0;
                }
                Err(_) => self.extra_ms = self.extra_ms.saturating_add(LEAD_MS),
            }
        }
    }
}

/// How a session ended.
pub(super) struct Session {
    /// What comes after it.
    pub(super) next: Option<Piece>,
    /// Why the decoder ended before its video did.
    pub(super) failure: Option<Ended>,
    /// The arrival of the last picture that was fed.
    pub(super) fed_until: i64,
}

/// Decodes from `first` on as long as the video goes on without a break.
pub(super) async fn session(
    command: &DecoderCommand,
    first: Gop,
    pieces: &mut Receiver<Piece>,
    stop: &AtomicBool,
    mut on_frame: impl FnMut(&Frame),
) -> Session {
    let shared = Shared {
        now: AtomicU64::new(0),
        frames: watch::Sender::new(0),
        next: Mutex::new(None),
    };
    let mut feed = Some(Feed {
        // The size and the codec string are for viewers.
        init: LiveInit::new(String::new(), first.init.into(), 0, 0),
        pictures: first.pictures.into(),
        pieces,
        shared: &shared,
        frames: shared.frames.subscribe(),
        zero: None,
        lead_ms: LEAD_MS,
        extra_ms: 0,
        stop,
    });
    // One session only: the next one would wait for a second, as for a camera.
    let subscribe = || std::future::ready(feed.take().ok_or(LiveError::ShuttingDown));
    let ended = {
        let (mut decoder, work) = supervise(command.clone(), RecordedClock(&shared), subscribe);
        let mut work = pin!(work);
        loop {
            let event = tokio::select! {
                event = decoder.next() => event,
                () = &mut work => break None,
            };
            match event {
                Some(DecoderEvent::Frame(frame)) => {
                    on_frame(&frame);
                    shared.frames.send_modify(|n| *n = n.saturating_add(1));
                }
                Some(DecoderEvent::Ended(ended)) => break Some(ended),
                _ => break None,
            }
        }
    };
    let is_done =
        |ended: &Ended| matches!(ended.cause, DecodeEnd::InputEnded(LiveEndReason::Shutdown));
    Session {
        fed_until: i64::try_from(shared.now.into_inner()).unwrap_or(i64::MAX),
        failure: ended.filter(|ended| !is_done(ended)),
        next: shared
            .next
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner),
    }
}
