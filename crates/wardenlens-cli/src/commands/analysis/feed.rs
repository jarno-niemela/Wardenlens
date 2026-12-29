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
    taken: Mutex<Taken>,
    waits: AtomicU64,
}

impl Shared {
    fn new(first: &Gop) -> Self {
        let mut taken = Taken::default();
        taken.add(first);
        Self {
            now: AtomicU64::new(0),
            frames: watch::Sender::new(0),
            next: Mutex::new(None),
            taken: Mutex::new(taken),
            waits: AtomicU64::new(0),
        }
    }
}

/// The video that a session has taken over from the reader, whether the decoder got it or not.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Taken {
    pub(super) ms: i64,
    /// The sums of [`Gop::step`]: those later and those earlier.
    pub(super) late: i64,
    pub(super) early: i64,
    pub(super) end: i64,
}

impl Taken {
    pub(super) fn add(&mut self, gop: &Gop) {
        self.ms = self.ms.saturating_add(gop.ms);
        self.late = self.late.saturating_add(gop.step.max(0));
        self.early = self.early.saturating_add(gop.step.min(0));
        self.end = gop.end;
    }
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
    /// The frames when that was last decided.
    seen: u64,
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
                Some(Piece::Gop(gop)) if !gop.is_new => {
                    let taken = self.shared.taken.lock();
                    taken.unwrap_or_else(PoisonError::into_inner).add(&gop);
                    self.pictures.extend(gop.pictures);
                }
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
        if self.stop.load(Ordering::Relaxed) {
            return LiveItem::End(LiveEndReason::Shutdown);
        }
        let at = u64::try_from(at).unwrap_or(0);
        self.shared.now.store(at, Ordering::Relaxed);
        LiveItem::Fragment(picture)
    }
}

impl Feed<'_> {
    /// Until the frames are close enough behind the picture at `media_ms`, or the user ends the run.
    async fn wait_for_frames(&mut self, media_ms: u64) {
        loop {
            let frames = *self.frames.borrow_and_update();
            if frames > self.seen {
                if self.seen < KNOWN_AFTER {
                    let needed = self.lead_ms.saturating_add(self.extra_ms);
                    self.lead_ms = needed.min(MOST_LEAD_MS);
                }
                self.extra_ms = 0;
                self.seen = frames;
            }
            let ahead = media_ms.saturating_sub(frames.saturating_mul(FRAME_MS));
            let is_close = ahead <= self.lead_ms.saturating_add(self.extra_ms);
            if is_close || self.stop.load(Ordering::Relaxed) {
                return;
            }
            // A decoder that says nothing gets the video all the same: it may not be able to decode this part.
            if timeout(STARVED, self.frames.changed()).await.is_err() {
                self.extra_ms = self.extra_ms.saturating_add(LEAD_MS);
                if frames > 0 {
                    self.shared.waits.fetch_add(1, Ordering::Relaxed);
                }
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
    pub(super) taken: Taken,
    pub(super) frames: u64,
    /// How often a decoder that worked gave nothing for a second of real time and was fed more. Its next frames can look
    /// late, which starts a warm-up that the camera did not cause.
    pub(super) waits: u64,
}

/// Decodes from `first` on as long as the video goes on without a break.
pub(super) async fn session(
    command: &DecoderCommand,
    first: Gop,
    pieces: &mut Receiver<Piece>,
    stop: &AtomicBool,
    mut on_frame: impl FnMut(&Frame),
) -> Session {
    let shared = Shared::new(&first);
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
        seen: 0,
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
        frames: *shared.frames.borrow(),
        waits: shared.waits.into_inner(),
        taken: shared
            .taken
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner),
        failure: ended.filter(|ended| !is_done(ended)),
        next: shared
            .next
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner),
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test code over small numbers; an overflow is a failing test"
)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    fn shared() -> Shared {
        Shared::new(&Gop {
            is_new: true,
            init: Vec::new(),
            pictures: Vec::new(),
            step: 0,
            ms: 0,
            end: 0,
        })
    }

    /// 100 pictures of 200 ms.
    fn feed<'a>(
        shared: &'a Shared,
        pieces: &'a mut Receiver<Piece>,
        stop: &'a AtomicBool,
    ) -> Feed<'a> {
        let picture =
            |n: u64| LiveFragment::new(0, 900 + n * 18_000, 18_000, n == 0, Vec::new().into());
        Feed {
            init: LiveInit::new(String::new(), Vec::new().into(), 0, 0),
            pictures: (0..100).map(|n| (0, picture(n))).collect(),
            pieces,
            shared,
            frames: shared.frames.subscribe(),
            zero: None,
            lead_ms: LEAD_MS,
            extra_ms: 0,
            seen: 0,
            stop,
        }
    }

    /// The next pictures: how many come at which time, in virtual milliseconds from `start`.
    async fn times(feed: &mut Feed<'_>, start: Instant, count: usize) -> Vec<(u128, u32)> {
        let mut times: Vec<(u128, u32)> = Vec::new();
        for _ in 0..count {
            assert!(matches!(feed.next().await, LiveItem::Fragment(_)));
            let now = start.elapsed().as_millis();
            match times.last_mut() {
                Some((at, count)) if *at == now => *count += 1,
                _ => times.push((now, 1)),
            }
        }
        times
    }

    #[tokio::test(start_paused = true)]
    async fn a_decoder_that_says_nothing_gets_a_second_of_video_per_second() {
        let (shared, stop) = (shared(), AtomicBool::new(false));
        let (_sender, mut pieces) = tokio::sync::mpsc::channel(1);
        let mut feed = feed(&shared, &mut pieces, &stop);
        // Up to 1000, 2000 and 3000 ms.
        let expected = vec![(0, 6), (1000, 5), (2000, 5)];
        assert_eq!(times(&mut feed, Instant::now(), 16).await, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_first_frames_needed_is_kept_up_to_2_s() {
        let (shared, stop) = (shared(), AtomicBool::new(false));
        let (_sender, mut pieces) = tokio::sync::mpsc::channel(1);
        let (mut feed, start) = (feed(&shared, &mut pieces, &stop), Instant::now());
        assert_eq!(times(&mut feed, start, 7).await, vec![(0, 6), (1000, 1)]);
        // One frame shows up to 200 ms, and 2 s more are fed: up to 2200 ms.
        shared.frames.send_replace(1);
        let next = times(&mut feed, start, 6).await;
        assert_eq!(next, vec![(1000, 5), (2000, 1)]);
        // Not 3 s: up to 2400 ms, which has been fed. The next picture is at 2600 ms.
        shared.frames.send_replace(2);
        assert_eq!(times(&mut feed, start, 1).await, vec![(3000, 1)]);
    }

    #[tokio::test(start_paused = true)]
    async fn later_frames_do_not_change_the_lead() {
        let (shared, stop) = (shared(), AtomicBool::new(false));
        let (_sender, mut pieces) = tokio::sync::mpsc::channel(1);
        let (mut feed, start) = (feed(&shared, &mut pieces, &stop), Instant::now());
        // 25 frames show 5 s: up to 6000 ms, then one picture more after a second.
        shared.frames.send_replace(25);
        assert_eq!(times(&mut feed, start, 32).await, vec![(0, 31), (1000, 1)]);
        // Up to 6200 ms, which has been fed.
        shared.frames.send_replace(26);
        assert_eq!(times(&mut feed, start, 1).await, vec![(2000, 1)]);
    }

    /// Only what a decoder that had worked waited for tells of a busy computer.
    #[tokio::test(start_paused = true)]
    async fn waits_are_counted_after_the_first_frame() {
        let (shared, stop) = (shared(), AtomicBool::new(false));
        let (_sender, mut pieces) = tokio::sync::mpsc::channel(1);
        let (mut feed, start) = (feed(&shared, &mut pieces, &stop), Instant::now());
        times(&mut feed, start, 7).await;
        assert_eq!(shared.waits.load(Ordering::Relaxed), 0);
        shared.frames.send_replace(1);
        times(&mut feed, start, 6).await;
        assert_eq!(shared.waits.load(Ordering::Relaxed), 1);
    }

    /// The next picture is hours later: the wait is as long as the picture, and a stop ends it all the same.
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_a_long_wait() {
        let (shared, stop) = (shared(), AtomicBool::new(false));
        let (_sender, mut pieces) = tokio::sync::mpsc::channel(1);
        let (feed, start) = (feed(&shared, &mut pieces, &stop), Instant::now());
        let mut feed = feed;
        let set = async {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            stop.store(true, Ordering::Relaxed);
        };
        tokio::join!(feed.wait_for_frames(40_000_000), set);
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_it_within_a_second() {
        let (shared, stop) = (shared(), AtomicBool::new(false));
        let (_sender, mut pieces) = tokio::sync::mpsc::channel(1);
        let (mut feed, start) = (feed(&shared, &mut pieces, &stop), Instant::now());
        times(&mut feed, start, 6).await;
        let set = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            stop.store(true, Ordering::Relaxed);
        };
        let (item, ()) = tokio::join!(feed.next(), set);
        assert!(matches!(item, LiveItem::End(LiveEndReason::Shutdown)));
        assert_eq!(start.elapsed(), STARVED);
    }
}
